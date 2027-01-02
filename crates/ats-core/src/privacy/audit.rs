//! The compliance audit trail (`audit_logs`, consent and privacy spec §5.5, §7.7).
//!
//! One append-only row per privacy-relevant action by staff, candidates, and the system. A row
//! is built from an [`AuditEvent`], whose variants carry only IDs and closed-set values, so the
//! `details` column can never hold a name, an email, a phone number, an IP address, a user
//! agent, or free text (decision B2). The trace ID is kept only when it is a UUID, the form
//! Veytor generates: a client may send its own request ID, which is free text.

use std::fmt;

use jiff::Timestamp;
use jiff::civil::Date;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::candidates::identity::KeyKind;
use crate::country_packs::Purpose;
use crate::extensions::compliance::Pack;
use crate::gate_proposals::{Decision, Gate};
use crate::ids::{
    AiAuditEntryId, ApiKeyId, AuditLogId, BusinessUnitId, CandidateId, CareerSiteRevisionId,
    ChannelAccountId, ConsentId, InterviewerPoolId, JobApprovalId, JobId, JobOfferId, JobOpeningId,
    LinkShareGrantId, McpGateProposalId, OfferEmailId, OrganizationId, PortalLinkId,
    PortalSessionId, RediscoverySuggestionId, StageAutomationRunId, UserId, WebhookDeliveryId,
    WebhookEndpointId,
};
use crate::jobs::JobStatus;
use crate::privacy::ai_audit::TalentSearchKind;
use crate::privacy::requests::{IdentityConfirmedVia, RequestKind};
use crate::scheduling::calendar::ReconnectReason;

/// Every action the trail records (spec §7.7). Later slices write the ones this slice does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AuditAction {
    CandidateCreated,
    OutreachLinkKeyRevoked,
    OutreachProfileImported,
    OutreachProspectAdded,
    OutreachProspectDismissed,
    OutreachSequenceCreated,
    OutreachSequenceUpdated,
    OutreachSequenceActivated,
    OutreachSequenceArchived,
    CandidateUpdated,
    /// A write added, changed or cleared a candidate's email or phone (ADR 0010 section 5): the
    /// key kind and the change, never a value.
    CandidateContactKeyChanged,
    /// The privacy notice was accepted by the provider (consent and privacy spec §7.12): the
    /// channel only.
    PrivacyNoticeSent,
    /// A send that may or may not have reached the person: never retried, staff give the notice
    /// another way.
    PrivacyNoticeAmbiguous,
    /// No address, or no channel for it: the closed outcome only.
    PrivacyNoticeUndelivered,
    /// A correction of the covered address reopened the notice: the address kind only.
    PrivacyNoticeReopened,
    /// Staff recorded that the notice was given outside Veytor: `received_via` only.
    PrivacyNoticeRecorded,
    /// A user with `privacy.manage` checked the person and the phone, which enrolled it:
    /// `received_via` only, never the number (ADR 0010 section 5).
    CandidatePhoneEnrolled,
    PortalRecoveryCodeSent,
    /// The notice of a change of a contact key reached the person's other contact key.
    KeyNoticeSent,
    /// A change of a contact key had no reachable contact key to announce it to.
    KeyNoticeUndelivered,
    /// The send may have been accepted, but its outcome could not be confirmed.
    KeyNoticeAmbiguous,
    ConsentGranted,
    ConsentWithdrawn,
    ConsentExpired,
    PortalLinkSent,
    PortalLinkSendUnknown,
    PortalSignedIn,
    /// The first part of a candidate export was released to its caller.
    ExportStarted,
    ExportGenerated,
    /// A completed export was downloaded again.
    ExportRedelivered,
    ComplianceExportGenerated,
    PrivacyRequestCreated,
    /// A user with `privacy.manage` recorded that they checked the person of a request filed in
    /// a phone session (ADR 0010 section 5), or the person confirmed it by an email link.
    PrivacyRequestIdentityChecked,
    PrivacyRequestResolved,
    ErasureScheduled,
    ErasureCompleted,
    RetentionAnonymized,
    AiSkippedNoConsent,
    AiDiscardedConsentChanged,
    AiDiscardedSuperseded,
    AiFailedAfterCall,
    AiAuditChainVerified,
    TalentPoolSearched,
    TalentPoolKeyLookedUp,
    TalentRediscoveryCompleted,
    RediscoverySuggestionAdded,
    RediscoverySuggestionDismissed,
    BusinessUnitRetentionChanged,
    JobCreated,
    JobValidThroughChanged,
    PipelineStageCreated,
    PipelineStageUpdated,
    PipelineStageArchived,
    ApplicationCreated,
    ApplicationResubmitted,
    ApplicationSubmissionConfirmed,
    ApplicationSubmissionDropped,
    ApplicationSubmissionsErased,
    TalentPoolSubmissionConfirmed,
    TalentPoolSubmissionDropped,
    ApplicationStageMoved,
    AutomationEmailSent,
    ScorecardPanelChanged,
    ScorecardSubmitted,
    /// The AI Job Architect drafted a proposal for a job (ADR 0005 §3): the gateway call's
    /// IDs and outcome and the guardrail rule IDs it produced, never the brief or proposal.
    JobAiDraftGenerated,
    /// A messaging channel account was created (async screening spec §7.3).
    MessagingAccountCreated,
    /// A messaging channel account changed: the field names, never the values.
    MessagingAccountUpdated,
    MessagingAccountDisabled,
    /// A job's screening questions were saved (async screening spec §7.4).
    ScreeningQuestionsUpdated,
    /// Assessment templates and a job's ideal DISC profile (assessments spec §7.2).
    AssessmentTemplateCreated,
    AssessmentTemplateUpdated,
    AssessmentTemplateArchived,
    AssessmentSent,
    AssessmentResent,
    AssessmentCancelled,
    AssessmentVoided,
    AssessmentLinkShared,
    AssessmentStarted,
    AssessmentFinalized,
    AssessmentInvitationEmailSent,
    JobIdealDiscProfileChanged,
    /// A job's match settings were saved (resume matching spec §7.5).
    JobMatchSettingsUpdated,
    /// Staff started a screening session (async screening spec §7.5).
    ScreeningStarted,
    /// A screening session moved to another status (spec §6.1).
    ScreeningStatusChanged,
    /// A screening message reached its provider (spec §7.8).
    MessagingMessageSent,
    /// Staff cancelled a screening session (spec §7.5).
    ScreeningCancelled,
    /// Staff confirmed the historical recipient of a session was the candidate (spec §6.2).
    ScreeningRecipientConfirmed,
    /// Staff played a screening answer (spec §7.5).
    ScreeningAudioAccessed,
    /// A job was submitted for approval (job requisitions spec §7.4).
    JobSubmitted,
    /// A submission was withdrawn before it was decided.
    JobWithdrawn,
    /// A submission was approved and the job opened.
    JobApproved,
    /// A submission was rejected; the comment is never recorded here.
    JobRejected,
    /// An open job went back to draft.
    JobUnpublished,
    /// A draft or open job was closed.
    JobClosed,
    /// An opening was filled.
    JobOpeningFilled,
    /// An opening was cancelled.
    JobOpeningCancelled,
    /// A filled opening was reopened.
    JobOpeningReopened,
    /// The last open opening was filled and the job became filled.
    JobFilled,
    /// A `privacy.manage` user changed the daily code send ceiling (consent spec §7.13).
    CodeChannelCeilingChanged,
    /// A `privacy.manage` user raised today's code send ceiling; it adds to recovery only.
    CodeChannelCeilingRaisedToday,
    /// `offer.created` (offers spec §7.2): IDs, statuses and field names only.
    OfferCreated,
    /// `offer.updated` (offers spec §7.2): IDs, statuses and field names only.
    OfferUpdated,
    /// `offer.submitted` (offers spec §7.2): IDs, statuses and field names only.
    OfferSubmitted,
    /// `offer.approved` (offers spec §7.2): IDs, statuses and field names only.
    OfferApproved,
    /// `offer.rejected` (offers spec §7.2): IDs, statuses and field names only.
    OfferRejected,
    /// `offer.recalled` (offers spec §7.2): IDs, statuses and field names only.
    OfferRecalled,
    /// `offer.reopened` (offers spec §7.2): IDs, statuses and field names only.
    OfferReopened,
    /// `offer.withdrawn` (offers spec §7.2): IDs, statuses and field names only.
    OfferWithdrawn,
    /// `scheduling.cancelled` (interview scheduling spec §7.6): the interview and who ended it.
    SchedulingCancelled,
    /// `offer.sent` (offers spec §7.6): IDs, the link version, and whether the contact changed
    /// since the approval. Never an address.
    OfferSent,
    /// `offer.resent` (offers spec §7.6): as `offer.sent`.
    OfferResent,
    /// `offer.shared` (offers spec §7.16): the offer and the share grant. Never the link.
    OfferShared,
    /// `offer.email_sent` (offers spec §7.8): IDs and the kind.
    OfferEmailSent,
    /// `offer.viewed` (offers spec §7.6): the candidate's first read of a link version.
    OfferViewed,
    /// `offer.accepted` (offers spec §7.7): IDs, the link version and what authorized it. Never
    /// the signature or a digest.
    OfferAccepted,
    /// `offer.declined` (offers spec §7.7): as `offer.accepted`, never the reason or the note.
    OfferDeclined,
    /// The first confirmation email of a day refused at the organization's ceiling
    /// (career-site spec §7.6).
    ConfirmationEmailCeilingReached,
    /// A `privacy.manage` user changed that ceiling.
    ConfirmationEmailCeilingChanged,
    CandidateDocumentDownloaded,
    CandidateDocumentUploaded,
    ApplicationResumeDocumentSelected,
    ResumeParseRequested,
    /// A mailed-in message was stored for review (resume matching spec §7.4).
    InboundEmailReceived,
    InboundEmailRefused,
    /// A person accepted or rejected a `pending_review` document.
    CandidateDocumentReviewed,
    /// A user created an MCP key (MCP spec §7.3).
    McpKeyCreated,
    /// An MCP key was revoked: by its user, an administrator, or an account recovery.
    McpKeyRevoked,
    /// `/mcp` recorded a gate decision for a person to confirm.
    McpGateProposalCreated,
    SchedulingPreferencesUpdated,
    SchedulingPoolCreated,
    SchedulingPoolUpdated,
    SchedulingPoolArchived,
    SchedulingCalendarConnected,
    SchedulingCalendarDisconnected,
    SchedulingCalendarNeedsReconnect,
    /// `scheduling.booked` (interview scheduling spec §7.6): IDs only.
    SchedulingBooked,
    InterviewCreated,
    InterviewSpeakersSet,
    InterviewRecordingAdded,
    InterviewRecordingDeleted,
    InterviewPurged,
    InterviewDeleted,
    SchedulingRescheduled,
    SchedulingLinkCreated,
    SchedulingLinkResent,
    SchedulingLinkShared,
    SchedulingLinkCancelled,
    SchedulingInvitationSent,
    SchedulingCalendarSynced,
    SchedulingCalendarConflict,
    SchedulingCalendarSyncFailed,
    SchedulingProviderEventUnverified,
    SchedulingProviderEventPurged,
    SchedulingProviderEventPurgeFailed,
    SchedulingConfirmationSent,
    SchedulingReminderSent,
    CandidateDossierRead,
    CareerSiteRevisionCreated,
    CareerSitePublished,
    CareerSiteAiGenerated,
    WebhookEndpointCreated,
    WebhookEndpointUpdated,
    WebhookEndpointDeleted,
    WebhookEndpointSecretRotated,
    WebhookEndpointTestSent,
    WebhookDeliveryRedelivered,
    ImportFinished,
    ImportConfirmed,
    SpamClusterReviewed,
    SpamClusterDetected,
}

impl AuditAction {
    pub const ALL: &'static [Self] = &[
        Self::ScreeningCancelled,
        Self::ScreeningRecipientConfirmed,
        Self::ScreeningAudioAccessed,
        Self::CandidateCreated,
        Self::OutreachLinkKeyRevoked,
        Self::OutreachProfileImported,
        Self::OutreachProspectAdded,
        Self::OutreachProspectDismissed,
        Self::OutreachSequenceCreated,
        Self::OutreachSequenceUpdated,
        Self::OutreachSequenceActivated,
        Self::OutreachSequenceArchived,
        Self::CandidateUpdated,
        Self::CandidateContactKeyChanged,
        Self::PrivacyNoticeSent,
        Self::PrivacyNoticeAmbiguous,
        Self::PrivacyNoticeUndelivered,
        Self::PrivacyNoticeReopened,
        Self::PrivacyNoticeRecorded,
        Self::CandidatePhoneEnrolled,
        Self::PortalRecoveryCodeSent,
        Self::KeyNoticeSent,
        Self::KeyNoticeUndelivered,
        Self::KeyNoticeAmbiguous,
        Self::ConsentGranted,
        Self::ConsentWithdrawn,
        Self::ConsentExpired,
        Self::PortalLinkSent,
        Self::PortalLinkSendUnknown,
        Self::PortalSignedIn,
        Self::ExportStarted,
        Self::ExportGenerated,
        Self::ExportRedelivered,
        Self::ComplianceExportGenerated,
        Self::PrivacyRequestCreated,
        Self::PrivacyRequestIdentityChecked,
        Self::PrivacyRequestResolved,
        Self::ErasureScheduled,
        Self::ErasureCompleted,
        Self::RetentionAnonymized,
        Self::AiSkippedNoConsent,
        Self::AiDiscardedConsentChanged,
        Self::AiDiscardedSuperseded,
        Self::AiFailedAfterCall,
        Self::AiAuditChainVerified,
        Self::TalentPoolSearched,
        Self::TalentPoolKeyLookedUp,
        Self::TalentRediscoveryCompleted,
        Self::RediscoverySuggestionAdded,
        Self::RediscoverySuggestionDismissed,
        Self::BusinessUnitRetentionChanged,
        Self::JobCreated,
        Self::JobValidThroughChanged,
        Self::PipelineStageCreated,
        Self::PipelineStageUpdated,
        Self::PipelineStageArchived,
        Self::ApplicationCreated,
        Self::ApplicationResubmitted,
        Self::ApplicationSubmissionConfirmed,
        Self::ApplicationSubmissionDropped,
        Self::ApplicationSubmissionsErased,
        Self::TalentPoolSubmissionConfirmed,
        Self::TalentPoolSubmissionDropped,
        Self::ApplicationStageMoved,
        Self::AutomationEmailSent,
        Self::ScorecardPanelChanged,
        Self::ScorecardSubmitted,
        Self::JobAiDraftGenerated,
        Self::MessagingAccountCreated,
        Self::MessagingAccountUpdated,
        Self::MessagingAccountDisabled,
        Self::ScreeningQuestionsUpdated,
        Self::AssessmentTemplateCreated,
        Self::AssessmentTemplateUpdated,
        Self::AssessmentTemplateArchived,
        Self::AssessmentSent,
        Self::AssessmentResent,
        Self::AssessmentCancelled,
        Self::AssessmentVoided,
        Self::AssessmentLinkShared,
        Self::AssessmentStarted,
        Self::AssessmentFinalized,
        Self::AssessmentInvitationEmailSent,
        Self::JobIdealDiscProfileChanged,
        Self::JobMatchSettingsUpdated,
        Self::ScreeningStarted,
        Self::ScreeningStatusChanged,
        Self::MessagingMessageSent,
        Self::JobSubmitted,
        Self::JobWithdrawn,
        Self::JobApproved,
        Self::JobRejected,
        Self::JobUnpublished,
        Self::JobClosed,
        Self::JobOpeningFilled,
        Self::JobOpeningCancelled,
        Self::JobOpeningReopened,
        Self::JobFilled,
        Self::CareerSiteRevisionCreated,
        Self::CareerSitePublished,
        Self::CareerSiteAiGenerated,
        Self::CodeChannelCeilingChanged,
        Self::CodeChannelCeilingRaisedToday,
        Self::OfferCreated,
        Self::OfferUpdated,
        Self::OfferSubmitted,
        Self::OfferApproved,
        Self::OfferRejected,
        Self::OfferRecalled,
        Self::OfferReopened,
        Self::OfferWithdrawn,
        Self::SchedulingCancelled,
        Self::OfferSent,
        Self::OfferResent,
        Self::OfferShared,
        Self::OfferEmailSent,
        Self::OfferViewed,
        Self::OfferAccepted,
        Self::OfferDeclined,
        Self::ConfirmationEmailCeilingReached,
        Self::ConfirmationEmailCeilingChanged,
        Self::CandidateDocumentDownloaded,
        Self::CandidateDocumentUploaded,
        Self::ApplicationResumeDocumentSelected,
        Self::ResumeParseRequested,
        Self::InboundEmailReceived,
        Self::InboundEmailRefused,
        Self::CandidateDocumentReviewed,
        Self::McpKeyCreated,
        Self::McpKeyRevoked,
        Self::McpGateProposalCreated,
        Self::SchedulingPreferencesUpdated,
        Self::SchedulingPoolCreated,
        Self::SchedulingPoolUpdated,
        Self::SchedulingPoolArchived,
        Self::SchedulingCalendarConnected,
        Self::SchedulingCalendarDisconnected,
        Self::SchedulingCalendarNeedsReconnect,
        Self::SchedulingBooked,
        Self::InterviewCreated,
        Self::InterviewSpeakersSet,
        Self::InterviewRecordingAdded,
        Self::InterviewRecordingDeleted,
        Self::InterviewPurged,
        Self::InterviewDeleted,
        Self::SchedulingRescheduled,
        Self::SchedulingLinkCreated,
        Self::SchedulingLinkResent,
        Self::SchedulingLinkShared,
        Self::SchedulingLinkCancelled,
        Self::SchedulingInvitationSent,
        Self::SchedulingCalendarSynced,
        Self::SchedulingCalendarConflict,
        Self::SchedulingCalendarSyncFailed,
        Self::SchedulingProviderEventUnverified,
        Self::SchedulingProviderEventPurged,
        Self::SchedulingProviderEventPurgeFailed,
        Self::SchedulingConfirmationSent,
        Self::SchedulingReminderSent,
        Self::CandidateDossierRead,
        Self::WebhookEndpointCreated,
        Self::WebhookEndpointUpdated,
        Self::WebhookEndpointDeleted,
        Self::WebhookEndpointSecretRotated,
        Self::WebhookEndpointTestSent,
        Self::WebhookDeliveryRedelivered,
        Self::ImportFinished,
        Self::ImportConfirmed,
        Self::SpamClusterReviewed,
        Self::SpamClusterDetected,
    ];

    /// The stable name, such as `consent.granted`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CandidateCreated => "candidate.created",
            Self::OutreachLinkKeyRevoked => "outreach.link_key_revoked",
            Self::OutreachProfileImported => "outreach.profile_imported",
            Self::OutreachProspectAdded => "outreach.prospect_added",
            Self::OutreachProspectDismissed => "outreach.prospect_dismissed",
            Self::OutreachSequenceCreated => "outreach.sequence_created",
            Self::OutreachSequenceUpdated => "outreach.sequence_updated",
            Self::OutreachSequenceActivated => "outreach.sequence_activated",
            Self::OutreachSequenceArchived => "outreach.sequence_archived",
            Self::CandidateUpdated => "candidate.updated",
            Self::CandidateContactKeyChanged => "candidate.contact_key_changed",
            Self::PrivacyNoticeSent => "privacy_notice.sent",
            Self::PrivacyNoticeAmbiguous => "privacy_notice.ambiguous",
            Self::PrivacyNoticeUndelivered => "privacy_notice.undelivered",
            Self::PrivacyNoticeReopened => "privacy_notice.reopened",
            Self::PrivacyNoticeRecorded => "privacy_notice.recorded",
            Self::CandidatePhoneEnrolled => "candidate.phone_enrolled",
            Self::PortalRecoveryCodeSent => "portal.recovery_code_sent",
            Self::KeyNoticeSent => "key_notice.sent",
            Self::KeyNoticeUndelivered => "key_notice.undelivered",
            Self::KeyNoticeAmbiguous => "key_notice.ambiguous",
            Self::ConsentGranted => "consent.granted",
            Self::ConsentWithdrawn => "consent.withdrawn",
            Self::ConsentExpired => "consent.expired",
            Self::PortalLinkSent => "portal.link_sent",
            Self::PortalLinkSendUnknown => "portal.link_send_unknown",
            Self::PortalSignedIn => "portal.signed_in",
            Self::ExportStarted => "export.started",
            Self::ExportGenerated => "export.generated",
            Self::ExportRedelivered => "export.redelivered",
            Self::ComplianceExportGenerated => "compliance_export.generated",
            Self::PrivacyRequestCreated => "privacy_request.created",
            Self::PrivacyRequestIdentityChecked => "privacy_request.identity_checked",
            Self::PrivacyRequestResolved => "privacy_request.resolved",
            Self::ErasureScheduled => "erasure.scheduled",
            Self::ErasureCompleted => "erasure.completed",
            Self::RetentionAnonymized => "retention.anonymized",
            Self::AiSkippedNoConsent => "ai.skipped_no_consent",
            Self::AiDiscardedConsentChanged => "ai.discarded_consent_changed",
            Self::AiDiscardedSuperseded => "ai.discarded_superseded",
            Self::AiFailedAfterCall => "ai.failed_after_call",
            Self::AiAuditChainVerified => "ai_audit.chain_verified",
            Self::TalentPoolSearched => "talent_pool.searched",
            Self::TalentPoolKeyLookedUp => "talent_pool.key_looked_up",
            Self::TalentRediscoveryCompleted => "talent_rediscovery.completed",
            Self::RediscoverySuggestionAdded => "rediscovery_suggestion.added",
            Self::RediscoverySuggestionDismissed => "rediscovery_suggestion.dismissed",
            Self::BusinessUnitRetentionChanged => "business_unit.retention_changed",
            Self::JobCreated => "job.created",
            Self::JobValidThroughChanged => "job.valid_through_changed",
            Self::PipelineStageCreated => "pipeline.stage_created",
            Self::PipelineStageUpdated => "pipeline.stage_updated",
            Self::PipelineStageArchived => "pipeline.stage_archived",
            Self::ApplicationCreated => "application.created",
            Self::ApplicationResubmitted => "application.resubmitted",
            Self::ApplicationSubmissionConfirmed => "application.submission_confirmed",
            Self::ApplicationSubmissionDropped => "application.submission_dropped",
            Self::ApplicationSubmissionsErased => "application.submissions_erased",
            Self::TalentPoolSubmissionConfirmed => "talent_pool.submission_confirmed",
            Self::TalentPoolSubmissionDropped => "talent_pool.submission_dropped",
            Self::ApplicationStageMoved => "application.stage_moved",
            Self::AutomationEmailSent => "automation.email_sent",
            Self::ScorecardPanelChanged => "scorecard.panel_changed",
            Self::ScorecardSubmitted => "scorecard.submitted",
            Self::JobAiDraftGenerated => "job.ai_draft_generated",
            Self::MessagingAccountCreated => "messaging.account_created",
            Self::MessagingAccountUpdated => "messaging.account_updated",
            Self::MessagingAccountDisabled => "messaging.account_disabled",
            Self::ScreeningQuestionsUpdated => "screening.questions_updated",
            Self::AssessmentTemplateCreated => "assessment.template_created",
            Self::AssessmentTemplateUpdated => "assessment.template_updated",
            Self::AssessmentTemplateArchived => "assessment.template_archived",
            Self::AssessmentSent => "assessment.sent",
            Self::AssessmentResent => "assessment.resent",
            Self::AssessmentCancelled => "assessment.cancelled",
            Self::AssessmentVoided => "assessment.voided",
            Self::AssessmentLinkShared => "assessment.link_shared",
            Self::AssessmentStarted => "assessment.started",
            Self::AssessmentFinalized => "assessment.finalized",
            Self::AssessmentInvitationEmailSent => "assessment.invitation_email_sent",
            Self::JobIdealDiscProfileChanged => "job.ideal_disc_profile_changed",
            Self::JobMatchSettingsUpdated => "job.match_settings_updated",
            Self::ScreeningStarted => "screening.started",
            Self::ScreeningStatusChanged => "screening.status_changed",
            Self::MessagingMessageSent => "messaging.message_sent",
            Self::ScreeningCancelled => "screening.cancelled",
            Self::ScreeningRecipientConfirmed => "screening.recipient_confirmed",
            Self::ScreeningAudioAccessed => "screening.audio_accessed",
            Self::JobSubmitted => "job.submitted",
            Self::JobWithdrawn => "job.withdrawn",
            Self::JobApproved => "job.approved",
            Self::JobRejected => "job.rejected",
            Self::JobUnpublished => "job.unpublished",
            Self::JobClosed => "job.closed",
            Self::JobOpeningFilled => "job.opening_filled",
            Self::JobOpeningCancelled => "job.opening_cancelled",
            Self::JobOpeningReopened => "job.opening_reopened",
            Self::JobFilled => "job.filled",
            Self::CareerSiteRevisionCreated => "career_site.revision_created",
            Self::CareerSitePublished => "career_site.published",
            Self::CareerSiteAiGenerated => "career_site.ai_generated",
            Self::CodeChannelCeilingChanged => "code_channel.ceiling_changed",
            Self::CodeChannelCeilingRaisedToday => "code_channel.ceiling_raised_today",
            Self::OfferCreated => "offer.created",
            Self::OfferUpdated => "offer.updated",
            Self::OfferSubmitted => "offer.submitted",
            Self::OfferApproved => "offer.approved",
            Self::OfferRejected => "offer.rejected",
            Self::OfferRecalled => "offer.recalled",
            Self::OfferReopened => "offer.reopened",
            Self::OfferWithdrawn => "offer.withdrawn",
            Self::SchedulingCancelled => "scheduling.cancelled",
            Self::OfferSent => "offer.sent",
            Self::OfferResent => "offer.resent",
            Self::OfferShared => "offer.shared",
            Self::OfferEmailSent => "offer.email_sent",
            Self::OfferViewed => "offer.viewed",
            Self::OfferAccepted => "offer.accepted",
            Self::OfferDeclined => "offer.declined",
            Self::ConfirmationEmailCeilingReached => "confirmation_email.ceiling_reached",
            Self::ConfirmationEmailCeilingChanged => "confirmation_email.ceiling_changed",
            Self::CandidateDocumentDownloaded => "candidate_document.downloaded",
            Self::CandidateDocumentUploaded => "candidate_document.uploaded",
            Self::ApplicationResumeDocumentSelected => "application.resume_document_selected",
            Self::ResumeParseRequested => "resume_parse.requested",
            Self::InboundEmailReceived => "inbound_email.received",
            Self::InboundEmailRefused => "inbound_email.refused",
            Self::CandidateDocumentReviewed => "candidate_document.reviewed",
            Self::McpKeyCreated => "mcp_key.created",
            Self::McpKeyRevoked => "mcp_key.revoked",
            Self::McpGateProposalCreated => "mcp_gate_proposal.created",
            Self::SchedulingPreferencesUpdated => "scheduling.preferences_updated",
            Self::SchedulingPoolCreated => "scheduling.pool_created",
            Self::SchedulingPoolUpdated => "scheduling.pool_updated",
            Self::SchedulingPoolArchived => "scheduling.pool_archived",
            Self::SchedulingCalendarConnected => "scheduling.calendar_connected",
            Self::SchedulingCalendarDisconnected => "scheduling.calendar_disconnected",
            Self::SchedulingCalendarNeedsReconnect => "scheduling.calendar_needs_reconnect",
            Self::SchedulingBooked => "scheduling.booked",
            Self::InterviewCreated => "interview.created",
            Self::InterviewSpeakersSet => "interview.speakers_set",
            Self::InterviewRecordingAdded => "interview.recording_added",
            Self::InterviewRecordingDeleted => "interview.recording_deleted",
            Self::InterviewPurged => "interview.purged",
            Self::InterviewDeleted => "interview.deleted",
            Self::SchedulingRescheduled => "scheduling.rescheduled",
            Self::SchedulingLinkCreated => "scheduling.link_created",
            Self::SchedulingLinkResent => "scheduling.link_resent",
            Self::SchedulingLinkShared => "scheduling.link_shared",
            Self::SchedulingLinkCancelled => "scheduling.link_cancelled",
            Self::SchedulingInvitationSent => "scheduling.invitation_sent",
            Self::SchedulingCalendarSynced => "scheduling.calendar_synced",
            Self::SchedulingCalendarConflict => "scheduling.calendar_conflict",
            Self::SchedulingCalendarSyncFailed => "scheduling.calendar_sync_failed",
            Self::SchedulingProviderEventUnverified => "scheduling.provider_event_unverified",
            Self::SchedulingProviderEventPurged => "scheduling.provider_event_purged",
            Self::SchedulingProviderEventPurgeFailed => "scheduling.provider_event_purge_failed",
            Self::SchedulingConfirmationSent => "scheduling.confirmation_sent",
            Self::SchedulingReminderSent => "scheduling.reminder_sent",
            Self::CandidateDossierRead => "candidate.dossier_read",
            Self::WebhookEndpointCreated => "webhook_endpoint.created",
            Self::WebhookEndpointUpdated => "webhook_endpoint.updated",
            Self::WebhookEndpointDeleted => "webhook_endpoint.deleted",
            Self::WebhookEndpointSecretRotated => "webhook_endpoint.secret_rotated",
            Self::WebhookEndpointTestSent => "webhook_endpoint.test_sent",
            Self::WebhookDeliveryRedelivered => "webhook_delivery.redelivered",
            Self::ImportFinished => "import.finished",
            Self::ImportConfirmed => "import.confirmed",
            Self::SpamClusterReviewed => "spam_cluster.reviewed",
            Self::SpamClusterDetected => "spam_cluster.detected",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|action| action.as_str() == value)
    }
}

impl fmt::Display for AuditAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Who acted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Actor {
    User(UserId),
    ApiKey(ApiKeyId),
    /// A user through `/mcp`: with their MCP key, or `None` for a session call from the
    /// playground (ADR 0020 B6). Stored as the user, plus how they came.
    UserViaMcp {
        user: UserId,
        api_key_id: Option<ApiKeyId>,
    },
    /// A candidate, through the privacy portal.
    Candidate(CandidateId),
    /// Veytor itself, such as a request nobody signed in to make, or a job.
    System,
}

impl Actor {
    pub fn kind(self) -> &'static str {
        match self {
            Self::User(_) | Self::UserViaMcp { .. } => "user",
            Self::ApiKey(_) => "api_key",
            Self::Candidate(_) => "candidate",
            Self::System => "system",
        }
    }

    pub fn id(self) -> Option<Uuid> {
        match self {
            Self::User(id) | Self::UserViaMcp { user: id, .. } => Some(id.as_uuid()),
            Self::ApiKey(id) => Some(id.as_uuid()),
            Self::Candidate(id) => Some(id.as_uuid()),
            Self::System => None,
        }
    }

    pub fn to_json(self) -> Value {
        let mut value = json!({ "kind": self.kind(), "id": self.id() });
        if let Self::UserViaMcp { api_key_id, .. } = self {
            value["via"] = json!("mcp");
            if let Some(key) = api_key_id {
                value["via_api_key_id"] = json!(key.as_uuid());
            }
        }
        value
    }

    pub fn from_json(value: &Value) -> Option<Self> {
        let id = || {
            value
                .get("id")?
                .as_str()
                .and_then(|id| Uuid::try_parse(id).ok())
        };
        match value.get("kind")?.as_str()? {
            "user" => {
                let user = UserId::from_uuid(id()?);
                if value.get("via").and_then(Value::as_str) != Some("mcp") {
                    return Some(Self::User(user));
                }
                let api_key_id = match value.get("via_api_key_id") {
                    Some(key) => Some(ApiKeyId::from_uuid(Uuid::try_parse(key.as_str()?).ok()?)),
                    None => None,
                };
                Some(Self::UserViaMcp { user, api_key_id })
            }
            "api_key" => Some(Self::ApiKey(ApiKeyId::from_uuid(id()?))),
            "candidate" => Some(Self::Candidate(CandidateId::from_uuid(id()?))),
            "system" => Some(Self::System),
            _ => None,
        }
    }
}

/// What an action was about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subject {
    Candidate(CandidateId),
    /// The organization as a whole, such as its AI audit chain.
    Organization(OrganizationId),
    /// A job (job requisitions spec §7.4).
    Job(JobId),
    /// A business unit, such as its retention setting.
    BusinessUnit(BusinessUnitId),
    /// A webhook endpoint (MCP and webhooks spec §7.5).
    WebhookEndpoint(WebhookEndpointId),
    /// A messaging channel account (async screening spec §7.3).
    MessagingAccount(ChannelAccountId),
    /// A user, such as the owner of an MCP key.
    User(UserId),
    /// A batch of the migration importer.
    Import(crate::ids::ImportBatchId),
    /// A suspected spam cluster.
    SpamCluster(crate::ids::SpamClusterId),
    /// An assessment template (assessments spec §7.2).
    AssessmentTemplate(crate::ids::AssessmentTemplateId),
}

impl Subject {
    pub fn kind(self) -> &'static str {
        match self {
            Self::Candidate(_) => "candidate",
            Self::Organization(_) => "organization",
            Self::Job(_) => "job",
            Self::BusinessUnit(_) => "business_unit",
            Self::WebhookEndpoint(_) => "webhook_endpoint",
            Self::MessagingAccount(_) => "messaging_account",
            Self::User(_) => "user",
            Self::Import(_) => "import",
            Self::SpamCluster(_) => "spam_cluster",
            Self::AssessmentTemplate(_) => "assessment_template",
        }
    }

    pub fn id(self) -> Uuid {
        match self {
            Self::Candidate(id) => id.as_uuid(),
            Self::Organization(id) => id.as_uuid(),
            Self::Job(id) => id.as_uuid(),
            Self::BusinessUnit(id) => id.as_uuid(),
            Self::WebhookEndpoint(id) => id.as_uuid(),
            Self::MessagingAccount(id) => id.as_uuid(),
            Self::User(id) => id.as_uuid(),
            Self::Import(id) => id.as_uuid(),
            Self::SpamCluster(id) => id.as_uuid(),
            Self::AssessmentTemplate(id) => id.as_uuid(),
        }
    }

    pub fn to_json(self) -> Value {
        json!({ "kind": self.kind(), "id": self.id() })
    }
}

/// Why a magic link was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkReason {
    /// The candidate asked for one on the portal's sign-in page.
    SignIn,
    /// The privacy notice email sent when staff created the candidate (GDPR art. 14).
    PrivacyNotice,
}

impl LinkReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SignIn => "sign_in",
            Self::PrivacyNotice => "privacy_notice",
        }
    }
}

/// The proposal of `/mcp` whose confirmation closed a gate. The actor of the gate's row is the
/// person whose session confirmed it; the key only carried the proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProposalConfirmation {
    pub proposal_id: McpGateProposalId,
    pub via_api_key_id: Option<ApiKeyId>,
}

fn confirmed(mut details: Value, confirmation: Option<ProposalConfirmation>) -> Value {
    if let Some(confirmation) = confirmation {
        details["confirmed_proposal_id"] = json!(confirmation.proposal_id.as_uuid());
        if let Some(key) = confirmation.via_api_key_id {
            details["via_api_key_id"] = json!(key.as_uuid());
        }
    }
    details
}

/// A field of a candidate record, named in `candidate.updated` without its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CandidateField {
    FullName,
    Email,
    Phone,
    CountryCode,
    Locale,
    TaxId,
    LinkedinUrl,
    PostalCode,
    JobPreferences,
}

/// How the person was told, outside Veytor, that the privacy notice was given: the closed values
/// of `received_via` (consent and privacy spec §7.11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceivedVia {
    InPerson,
    PhoneCall,
    Letter,
    Other,
}

impl ReceivedVia {
    pub const ALL: [Self; 4] = [Self::InPerson, Self::PhoneCall, Self::Letter, Self::Other];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::InPerson => "in_person",
            Self::PhoneCall => "phone_call",
            Self::Letter => "letter",
            Self::Other => "other",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|via| via.as_str() == value)
    }
}

/// Why a notice reached nobody: the closed outcome of an undelivered notice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Undelivered {
    /// The candidate holds no email and no phone.
    NoAddress,
    /// The candidate holds a phone, and no code channel exists to reach it.
    ChannelUnavailable,
}

impl Undelivered {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoAddress => "no_address",
            Self::ChannelUnavailable => "channel_unavailable",
        }
    }
}

/// How a write changed one contact key (ADR 0010 section 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContactKeyChange {
    Added,
    Changed,
    Cleared,
}

impl ContactKeyChange {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Changed => "changed",
            Self::Cleared => "cleared",
        }
    }

    /// How a key went from `before` to `after`, or `None` when it did not change.
    pub fn between<T: PartialEq>(before: Option<&T>, after: Option<&T>) -> Option<Self> {
        match (before, after) {
            (None, None) => None,
            (None, Some(_)) => Some(Self::Added),
            (Some(_), None) => Some(Self::Cleared),
            (Some(before), Some(after)) => (before != after).then_some(Self::Changed),
        }
    }
}

/// The two keys whose change is audited and announced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContactKey {
    Email,
    Phone,
}

impl ContactKey {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Email => "email",
            Self::Phone => "phone",
        }
    }
}

impl CandidateField {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FullName => "full_name",
            Self::Email => "email",
            Self::Phone => "phone",
            Self::CountryCode => "country_code",
            Self::Locale => "locale",
            Self::TaxId => "tax_id",
            Self::LinkedinUrl => "linkedin_url",
            Self::PostalCode => "postal_code",
            Self::JobPreferences => "job_preferences",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PipelineStageField {
    Name,
    Position,
    EntryAutomations,
}

/// How a career site revision was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevisionKind {
    Manual,
    Generate,
    Refine,
}

impl RevisionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Generate => "generate",
            Self::Refine => "refine",
        }
    }
}

/// The closed delivery outcomes of stage-entry email audits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationEmailOutcome {
    Sent,
    SentAfterErasure,
    SentSuperseded,
    PossiblySentAfterErasure,
}

/// The identity of one dispatched provider call in a content-free record: IDs only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchedCall {
    pub parse_id: Uuid,
    /// The purpose and the claimed attempt (ADR 0016 A3).
    pub attempt_key: String,
    /// The committed usage records of the requests sent, in dispatch order.
    pub usage_record_ids: Vec<Uuid>,
    /// Set on the call of an evaluation, which has no parse of its own.
    pub evaluation: Option<EvaluatedInputs>,
}

/// The application of an evaluation call and what it was computed from, as a digest: a failed
/// call is shown only while the application still has the same inputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvaluatedInputs {
    pub application_id: Uuid,
    /// Lowercase hex SHA-256 over IDs and versions only.
    pub inputs: String,
}

impl DispatchedCall {
    fn write(&self, details: &mut Value) {
        details["parse_id"] = json!(self.parse_id);
        details["call_attempt_key"] = json!(self.attempt_key);
        details["usage_record_ids"] = json!(self.usage_record_ids);
        if let Some(evaluation) = &self.evaluation {
            details["application_id"] = json!(evaluation.application_id);
            details["inputs"] = json!(evaluation.inputs);
        }
    }
}

/// Who removed a calendar connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CalendarDisconnectedBy {
    User,
    Admin,
    /// A reconnect to another account replaced it.
    Reconnect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssessmentAction {
    Sent,
    Resent,
    Cancelled,
    RecipientChanged,
    Voided,
    LinkShared,
    Started,
    Submitted,
    TimedOut,
    InvitationEmailSent,
}

/// One action and its details. Every value is an ID or a closed-set value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuditEvent {
    CandidateCreated,
    /// An account was created. `kind` is the channel kind name (`whatsapp` or `sms`); no
    /// identifier of the provider account and no secret appears.
    MessagingAccountCreated {
        kind: &'static str,
    },
    /// The names of the fields that changed, never their values (secrets included).
    MessagingAccountUpdated {
        fields: Vec<&'static str>,
    },
    MessagingAccountDisabled,
    AssessmentTemplateCreated,
    /// The names of the fields that changed, never their values.
    AssessmentTemplateUpdated {
        fields: Vec<&'static str>,
    },
    AssessmentTemplateArchived,
    Assessment {
        action: AssessmentAction,
        submission: crate::ids::AssessmentSubmissionId,
    },
    /// The subject names the job; the profile itself is not recorded.
    JobIdealDiscProfileChanged,
    /// A job's screening questions were saved: the job and how many questions it has now,
    /// never a text.
    ScreeningQuestionsUpdated {
        job_id: JobId,
        questions: u64,
    },
    /// A job's match settings before and after a save: they describe the job, not a person.
    JobMatchSettingsUpdated {
        job_id: JobId,
        old: serde_json::Value,
        new: serde_json::Value,
    },
    /// Staff started a screening. `contact_permission` is the attested permission to message
    /// the number (basis, attesting principal, and text identity), never the number.
    ScreeningStarted {
        session_id: Uuid,
        application_id: Uuid,
        channel: &'static str,
        contact_permission: Option<serde_json::Value>,
    },
    /// A session moved: the two statuses and why it ended, never a message.
    ScreeningStatusChanged {
        session_id: Uuid,
        from: &'static str,
        to: &'static str,
        end_reason: Option<&'static str>,
    },
    /// A message was sent: `outcome` is `sent` or `sent_after_erasure`, never a body or an
    /// address.
    MessagingMessageSent {
        session_id: Uuid,
        message_id: Uuid,
        role: String,
        outcome: &'static str,
    },
    /// Staff cancelled a session.
    ScreeningCancelled {
        session_id: Uuid,
    },
    /// Staff confirmed who a session's recipient was: IDs only.
    ScreeningRecipientConfirmed {
        session_id: Uuid,
        candidate_id: CandidateId,
        confirmed_by: Uuid,
    },
    ScreeningAudioAccessed {
        message_id: Uuid,
    },
    /// A contact correction withdrew a grant made in a session (spec §6.2).
    ScreeningConsentWithdrawn {
        purpose: Purpose,
        consent_id: ConsentId,
        notice_version: u32,
    },
    /// A grant the candidate made in a screening session (spec §5.7).
    ScreeningConsentGranted {
        purpose: Purpose,
        consent_id: ConsentId,
        notice_version: u32,
        session_id: Uuid,
    },
    /// A job was created as a draft. The subject is the job; the details hold nothing more, so
    /// no job text ever reaches the trail (job requisitions spec §7.4).
    JobCreated,
    PipelineStageCreated {
        stage_id: Uuid,
    },
    PipelineStageUpdated {
        stage_id: Uuid,
        changed_fields: Vec<PipelineStageField>,
    },
    PipelineStageArchived {
        stage_id: Uuid,
    },
    /// A confirmed submission reached an application that already existed.
    ApplicationResubmitted {
        application_id: Uuid,
        job_id: JobId,
    },
    /// An applicant proved their contact key. `source` is set when this confirmation created the
    /// application, and `referral_link_id` with it, `null` unless the source is `referral`.
    ApplicationSubmissionConfirmed {
        application_id: Uuid,
        job_id: JobId,
        confirmed_via: &'static str,
        source: Option<&'static str>,
        referral_link_id: Option<Uuid>,
    },
    /// An unconfirmed submission was deleted. The reason is a fixed code.
    ApplicationSubmissionDropped {
        job_id: JobId,
        reason: &'static str,
    },
    /// Staff deleted a person's unconfirmed submissions. Only the count, never the email.
    ApplicationSubmissionsErased {
        count: u64,
    },
    /// A talent pool submission, one without a job, was confirmed.
    TalentPoolSubmissionConfirmed {
        confirmed_via: &'static str,
    },
    /// An unconfirmed talent pool submission was deleted. The reason is a fixed code.
    TalentPoolSubmissionDropped {
        reason: &'static str,
    },
    /// A consent ticked on the application form, granted at its confirmation.
    ConsentGrantedByConfirmation {
        purpose: Purpose,
        consent_id: ConsentId,
        notice_version: u32,
    },
    ApplicationCreated {
        application_id: Uuid,
        job_id: JobId,
        source: &'static str,
    },
    AutomationEmailSent {
        run_id: StageAutomationRunId,
        transition_id: Uuid,
        automation_id: Uuid,
        outcome: AutomationEmailOutcome,
    },
    ApplicationStageMoved {
        application_id: Uuid,
        job_id: JobId,
        from_stage_id: Uuid,
        to_stage_id: Uuid,
        bulk_move_id: Option<Uuid>,
    },
    ScorecardPanelChanged {
        application_id: Uuid,
        stage_id: Uuid,
        added: Vec<UserId>,
        removed: Vec<UserId>,
    },
    ScorecardSubmitted {
        application_id: Uuid,
        stage_id: Uuid,
        submission_id: Uuid,
    },
    /// The AI Job Architect generated a draft proposal for a job (ADR 0005 §3). `provider` is
    /// the provider kind name, `model` the model name, `outcome` the gateway outcome name
    /// (`success`, `not_configured`, ...), and `finding_rule_ids` the guardrail rules the
    /// proposal broke. The brief and the proposal text never appear.
    JobAiDraftGenerated {
        provider: Option<&'static str>,
        model: Option<String>,
        prompt_version: String,
        usage_record_id: Uuid,
        outcome: &'static str,
        finding_rule_ids: Vec<String>,
    },
    /// A job was submitted for approval (job requisitions spec §7.4): the approval's ID, the
    /// headcount, the rule set version, and the `warn` rule IDs the approver sees.
    JobSubmitted {
        approval_id: JobApprovalId,
        headcount: u32,
        rules_version: String,
        warning_rule_ids: Vec<String>,
    },
    /// A pending submission was withdrawn.
    JobWithdrawn {
        approval_id: JobApprovalId,
    },
    /// A submission was approved. `self_approved` is true when an owner approved their own
    /// submission (Q1).
    JobApproved {
        approval_id: JobApprovalId,
        headcount: u32,
        rules_version: String,
        warning_rule_ids: Vec<String>,
        self_approved: bool,
        /// Set when a proposal of `/mcp` was confirmed (MCP spec §6.3a).
        confirmation: Option<ProposalConfirmation>,
    },
    /// A submission was rejected. The comment is staff free text and never appears.
    JobRejected {
        approval_id: JobApprovalId,
        confirmation: Option<ProposalConfirmation>,
    },
    /// An open job went back to draft.
    JobUnpublished,
    /// A draft or open job was closed from `previous_status`, which cancelled
    /// `cancelled_openings` open openings.
    JobClosed {
        previous_status: JobStatus,
        cancelled_openings: u32,
    },
    /// An opening was filled.
    JobOpeningFilled {
        opening_id: JobOpeningId,
    },
    /// An opening was cancelled.
    JobOpeningCancelled {
        opening_id: JobOpeningId,
    },
    /// A filled opening was reopened.
    JobOpeningReopened {
        opening_id: JobOpeningId,
    },
    /// The job's last open opening was filled, so the job is `filled`.
    JobFilled,
    OfferCreated {
        offer_id: JobOfferId,
    },
    /// The names of the changed fields, never their values.
    OfferUpdated {
        offer_id: JobOfferId,
        fields: Vec<&'static str>,
    },
    OfferSubmitted {
        offer_id: JobOfferId,
        revision: i32,
        approver_user_ids: Vec<UserId>,
    },
    OfferApproved {
        offer_id: JobOfferId,
        revision: i32,
        self_approved: bool,
    },
    OfferRejected {
        offer_id: JobOfferId,
        revision: i32,
    },
    OfferRecalled {
        offer_id: JobOfferId,
    },
    OfferReopened {
        offer_id: JobOfferId,
    },
    OfferWithdrawn {
        offer_id: JobOfferId,
        reason: &'static str,
    },
    SchedulingCancelled {
        event_id: crate::ids::ScheduledEventId,
        /// `candidate`, `staff`, or `erasure`.
        by: &'static str,
    },
    OfferSent {
        offer_id: JobOfferId,
        link_version: i32,
        recipient_changed_since_approval: bool,
    },
    OfferResent {
        offer_id: JobOfferId,
        link_version: i32,
        recipient_changed_since_approval: bool,
    },
    OfferShared {
        offer_id: JobOfferId,
        share_grant_id: LinkShareGrantId,
    },
    OfferEmailSent {
        offer_id: JobOfferId,
        email_id: OfferEmailId,
        kind: &'static str,
    },
    OfferViewed {
        offer_id: JobOfferId,
        link_version: i32,
    },
    OfferAccepted {
        offer_id: JobOfferId,
        link_version: i32,
        answer_proof: &'static str,
    },
    OfferDeclined {
        offer_id: JobOfferId,
        link_version: i32,
        answer_proof: &'static str,
    },
    /// The public key ID and the number of reconciled backstops.
    OutreachLinkKeyRevoked {
        key_id: String,
        backstops: u64,
    },
    /// The names of the fields that changed, never their values.
    OutreachProfileImported {
        job_id: crate::ids::JobId,
        prospect_id: crate::ids::JobProspectId,
        candidate_created: bool,
        basis: &'static str,
        citation: &'static str,
        pack: &'static str,
        version: u32,
        fields: Vec<&'static str>,
    },
    OutreachProspectAdded {
        prospect_id: crate::ids::JobProspectId,
        job_id: crate::ids::JobId,
    },
    OutreachProspectDismissed {
        prospect_id: crate::ids::JobProspectId,
        job_id: crate::ids::JobId,
    },
    OutreachSequenceCreated {
        sequence_id: crate::ids::OutreachSequenceId,
        job_id: crate::ids::JobId,
        fields: Vec<&'static str>,
    },
    OutreachSequenceUpdated {
        sequence_id: crate::ids::OutreachSequenceId,
        job_id: crate::ids::JobId,
        fields: Vec<&'static str>,
    },
    OutreachSequenceActivated {
        sequence_id: crate::ids::OutreachSequenceId,
        job_id: crate::ids::JobId,
        fields: Vec<&'static str>,
    },
    OutreachSequenceArchived {
        sequence_id: crate::ids::OutreachSequenceId,
        job_id: crate::ids::JobId,
        fields: Vec<&'static str>,
    },
    CandidateUpdated {
        fields: Vec<CandidateField>,
    },
    /// The key kind and how it changed. The actor is the row's actor.
    CandidateContactKeyChanged {
        key: ContactKey,
        change: ContactKeyChange,
    },
    PrivacyNoticeSent {
        /// `email`: the only channel before the code channel of ADR 0010 section 5.
        channel: &'static str,
    },
    PrivacyNoticeAmbiguous {
        channel: &'static str,
    },
    PrivacyNoticeUndelivered {
        outcome: Undelivered,
    },
    PrivacyNoticeReopened {
        /// The kind of the address that was covered.
        address: ContactKey,
    },
    PrivacyNoticeRecorded {
        received_via: ReceivedVia,
    },
    CandidatePhoneEnrolled {
        received_via: ReceivedVia,
        /// The date staff entered; `None` only for the identity check of a waiting request,
        /// whose statement carries none.
        received_on: Option<Date>,
    },
    /// Staff sent a recovery code to the candidate's phone (ADR 0010 section 5). Never the number,
    /// the code or the handle.
    PortalRecoveryCodeSent {
        received_via: ReceivedVia,
        received_on: Date,
    },
    KeyNoticeSent {
        key: ContactKey,
        channel: &'static str,
    },
    KeyNoticeUndelivered {
        key: ContactKey,
        reason: Undelivered,
    },
    KeyNoticeAmbiguous {
        key: ContactKey,
    },
    ConsentGranted {
        purpose: Purpose,
        consent_id: ConsentId,
        notice_version: u32,
        portal_session_id: PortalSessionId,
    },
    /// A withdrawal: the candidate's own, through the portal session named, or one written by
    /// an erasure (spec §7.6), which names the portal session only when the candidate erased
    /// through the portal.
    ConsentWithdrawn {
        purpose: Purpose,
        consent_id: ConsentId,
        notice_version: u32,
        portal_session_id: Option<PortalSessionId>,
    },
    /// The sweeper found a grant past its `expires_at` that was still the pair's latest row
    /// (spec §7.8). `consent_id` is the new `expired` row; `grant_id` the grant it ends.
    ConsentExpired {
        purpose: Purpose,
        consent_id: ConsentId,
        grant_id: ConsentId,
        notice_version: u32,
    },
    PortalLinkSent {
        link_id: PortalLinkId,
        reason: LinkReason,
    },
    /// The sender stopped before it recorded what the provider answered: the email may or may
    /// not have left.
    PortalLinkSendUnknown {
        link_id: PortalLinkId,
        reason: LinkReason,
    },
    PortalSignedIn {
        portal_session_id: PortalSessionId,
        link_id: PortalLinkId,
    },
    /// A portal session opened by a one-time code (ADR 0010 section 5). `method` is
    /// `phone_code`; the code, the number and the challenge are never recorded.
    PortalSignedInByCode {
        portal_session_id: PortalSessionId,
        method: &'static str,
    },
    /// An AI job found no active consent and ended without calling the gateway (spec §7.2).
    /// `feature` is the feature's stable name, such as `resume.score`.
    AiSkippedNoConsent {
        purpose: Purpose,
        feature: &'static str,
    },
    /// The consent changed while an AI call ran, so its result was discarded (spec §7.2): the
    /// consent the call began under, and the pair's latest ledger row at the commit (`None` when
    /// the candidate has none, which cannot happen after a grant).
    AiDiscardedConsentChanged {
        purpose: Purpose,
        feature: &'static str,
        consent_id: ConsentId,
        latest_consent_id: Option<ConsentId>,
        /// The dispatched call, for a feature that accounts for each one (ADR 0016 A3).
        call: Option<DispatchedCall>,
    },
    /// A dispatched call's result was discarded because what it was read from no longer holds
    /// (ADR 0016 A3).
    AiDiscardedSuperseded {
        purpose: Purpose,
        feature: &'static str,
        call: DispatchedCall,
    },
    /// A dispatched call ended with no stored result (resume matching spec §6.1 step 6).
    AiFailedAfterCall {
        feature: &'static str,
        /// A closed code, never a provider's message.
        failure_code: &'static str,
        provider: Option<&'static str>,
        model: Option<String>,
        call: DispatchedCall,
    },
    /// A run of the organization's AI audit chain verification (spec §7.7) and its outcome.
    AiAuditChainVerified {
        verified: bool,
        entries: u64,
        erased_entries: u64,
        head_chain_seq: u64,
        broken_reason: Option<&'static str>,
        first_broken_entry_id: Option<AiAuditEntryId>,
    },
    ExportStarted {
        request_id: Uuid,
        /// The portal or staff session that asked.
        session_id: Uuid,
    },
    /// A lookup by identity key in the talent pool. Never the key or its digest.
    TalentPoolKeyLookedUp {
        key_kinds: Vec<KeyKind>,
        candidate_ids: Vec<CandidateId>,
    },
    /// A page of a talent search shown to a person (talent pool search spec §7.2): how it was
    /// asked, the size of the result, and the candidates of the page. Never the query or a
    /// fingerprint of it.
    TalentPoolSearched {
        kind: TalentSearchKind,
        total: u32,
        candidate_ids: Vec<CandidateId>,
    },
    /// A rediscovery run reached a final status (talent pool search spec §7.5): no count of
    /// suggestions, and no candidate.
    TalentRediscoveryCompleted {
        run_id: crate::ids::TalentRediscoveryRunId,
        status: &'static str,
        semantic: Option<&'static str>,
    },
    /// A person added a suggested candidate to the job's pipeline.
    RediscoverySuggestionAdded {
        suggestion_id: RediscoverySuggestionId,
        application_id: Uuid,
        candidate_id: CandidateId,
    },
    RediscoverySuggestionDismissed {
        suggestion_id: RediscoverySuggestionId,
        candidate_id: CandidateId,
    },
    ExportGenerated {
        request_id: Uuid,
    },
    ExportRedelivered {
        request_id: Uuid,
    },
    /// A generated compliance pack, identified by its kind and requested time window.
    ComplianceExportGenerated {
        pack: Pack,
        from: Timestamp,
        to: Timestamp,
    },
    PrivacyRequestCreated {
        request_id: Uuid,
    },
    /// A request staff recorded: IDs and closed values only, never the staff summary.
    PrivacyRequestRecorded {
        request_id: Uuid,
        kind: RequestKind,
        received_via: ReceivedVia,
        received_on: Date,
    },
    PrivacyRequestIdentityChecked {
        request_id: Uuid,
        via: IdentityConfirmedVia,
    },
    PrivacyRequestResolved {
        request_id: Uuid,
    },
    /// An erasure under a legal hold, recorded with the date it runs (spec §7.6).
    ErasureScheduled {
        request_id: Uuid,
        execute_after: Timestamp,
        previous_execute_after: Option<Timestamp>,
    },
    /// The candidate's personal data was erased on request; `objects` stored objects were queued
    /// for deletion.
    ErasureCompleted {
        request_id: Uuid,
        objects: u64,
    },
    /// The sweeper erased a candidate whose retention had ended (spec §7.8).
    RetentionAnonymized {
        request_id: Uuid,
        objects: u64,
    },
    /// A unit's retention setting changed (spec §5.2): the days before and after (`None` is the
    /// Country Pack default) and how many candidates' retention dates were recomputed.
    BusinessUnitRetentionChanged {
        previous_days: Option<u32>,
        retention_days: Option<u32>,
        candidates: u64,
    },
    /// The date an open job's posting stays valid changed (career builder spec §5.2): before and
    /// after, `None` for no date.
    JobValidThroughChanged {
        previous: Option<Timestamp>,
        valid_through: Option<Timestamp>,
    },
    /// A career site revision was stored (career site spec §7.3). The subject is the unit; no
    /// prompt or site text reaches the trail.
    CareerSiteRevisionCreated {
        revision_id: CareerSiteRevisionId,
        kind: RevisionKind,
    },
    /// A revision became the live one (career site spec §7.5). The subject is the unit.
    CareerSitePublished {
        revision_id: CareerSiteRevisionId,
        previous_revision_id: Option<CareerSiteRevisionId>,
    },
    /// A career site generation or refinement reached the gateway (career site spec §7.4). The
    /// subject is the unit; no prompt or site text reaches the trail.
    CareerSiteAiGenerated {
        provider: Option<&'static str>,
        model: Option<String>,
        usage_record_id: Uuid,
        outcome: &'static str,
    },
    /// A staff-recorded consent withdrawal (consent spec §7.11): the user is the actor, and the
    /// details carry how the person asked and that the user checked the identity, never a value.
    ConsentWithdrawnByStaff {
        purpose: Purpose,
        consent_id: ConsentId,
        notice_version: u32,
        received_via: ReceivedVia,
        received_on: Date,
    },
    /// The confirmation email ceiling changed: the old and the new value.
    ConfirmationEmailCeilingChanged {
        previous: i64,
        ceiling: i64,
    },
    /// Staff opened a candidate's document. Only its ID, never its name.
    CandidateDocumentDownloaded {
        document_id: Uuid,
    },
    /// Staff or an API key uploaded a resume. Only its ID, never its name.
    CandidateDocumentUploaded {
        document_id: Uuid,
    },
    /// A mailed-in message was stored for review. IDs and the relay's result, never the sender.
    InboundEmailReceived {
        receipt_id: Uuid,
        job_id: Option<JobId>,
        document_ids: Vec<Uuid>,
        /// The relay reported an aligned DMARC pass.
        relay_verified: bool,
    },
    /// A mailed-in message was refused: the reason code and nothing else.
    InboundEmailRefused {
        reason: &'static str,
    },
    CandidateDocumentReviewed {
        document_id: Uuid,
        decision: &'static str,
        /// The application an accept created or linked.
        application_id: Option<Uuid>,
    },
    /// Staff chose the resume document of an application.
    ApplicationResumeDocumentSelected {
        application_id: Uuid,
        document_id: Uuid,
    },
    /// Staff or an API key asked to parse a resume again: a new parse, or the one that already
    /// waits for consent.
    ResumeParseRequested {
        document_id: Uuid,
        parse_id: Uuid,
    },
    /// The daily code send ceiling changed (consent spec §7.13): the old and the new value.
    CodeChannelCeilingChanged {
        previous: i64,
        ceiling: i64,
    },
    /// Today's code send ceiling was raised (consent spec §7.13): the old and the new value.
    /// The difference adds to the recovery lane only.
    CodeChannelCeilingRaisedToday {
        previous: i64,
        today_ceiling: i64,
    },
    /// The row says only which organization and when.
    ConfirmationEmailCeilingReached,
    /// An MCP key was created; the subject is its user.
    McpKeyCreated {
        api_key_id: ApiKeyId,
    },
    /// An MCP key was revoked; the subject is its user. `revoked_by` names the administrator
    /// when someone other than the user revoked it.
    McpKeyRevoked {
        api_key_id: ApiKeyId,
        revoked_by: Option<UserId>,
    },
    /// `/mcp` recorded a gate decision for a person to confirm. Never the comment.
    McpGateProposalCreated {
        proposal_id: McpGateProposalId,
        gate: Gate,
        subject_id: Uuid,
        decision: Decision,
        /// The MCP key that carried it; `None` for a playground session call.
        via_api_key_id: Option<ApiKeyId>,
    },
    /// A candidate's record was handed to an agent through `/mcp`; the subject is the
    /// candidate.
    CandidateDossierRead {
        /// The parts returned, by name; never a value.
        sections: Vec<&'static str>,
    },
    /// The subject is the user whose preferences changed.
    SchedulingPreferencesUpdated,
    SchedulingPoolCreated {
        pool_id: InterviewerPoolId,
        member_user_ids: Vec<UserId>,
    },
    /// The names of the changed fields, never a value, and the members who joined or left.
    SchedulingPoolUpdated {
        pool_id: InterviewerPoolId,
        fields: Vec<&'static str>,
        added_user_ids: Vec<UserId>,
        removed_user_ids: Vec<UserId>,
    },
    SchedulingPoolArchived {
        pool_id: InterviewerPoolId,
    },
    /// The subject is the user whose calendar it is, as for the two events below.
    SchedulingCalendarConnected {
        connection_id: crate::ids::CalendarConnectionId,
    },
    SchedulingCalendarDisconnected {
        connection_id: crate::ids::CalendarConnectionId,
        by: CalendarDisconnectedBy,
    },
    SchedulingCalendarNeedsReconnect {
        connection_id: crate::ids::CalendarConnectionId,
        reason: ReconnectReason,
    },
    InterviewCreated {
        interview_id: crate::ids::InterviewId,
    },
    InterviewSpeakersSet {
        interview_id: crate::ids::InterviewId,
    },
    InterviewRecordingAdded {
        interview_id: crate::ids::InterviewId,
    },
    InterviewRecordingDeleted {
        interview_id: crate::ids::InterviewId,
    },
    InterviewPurged {
        interview_id: crate::ids::InterviewId,
    },
    InterviewDeleted {
        interview_id: crate::ids::InterviewId,
    },
    SchedulingBooked {
        event_id: crate::ids::ScheduledEventId,
        link_id: crate::ids::SchedulingLinkId,
        interviewer_user_id: UserId,
        pool_id: Option<InterviewerPoolId>,
        reminder_channel: &'static str,
        /// The pack text shown for a messaging channel, by name. Nothing of the number.
        consent_text: Option<&'static str>,
    },
    SchedulingRescheduled {
        event_id: crate::ids::ScheduledEventId,
        link_id: crate::ids::SchedulingLinkId,
    },
    SchedulingLinkCreated {
        link_id: crate::ids::SchedulingLinkId,
        application_id: crate::ids::ApplicationId,
    },
    SchedulingLinkResent {
        link_id: crate::ids::SchedulingLinkId,
        link_version: i32,
    },
    SchedulingLinkShared {
        link_id: crate::ids::SchedulingLinkId,
        link_version: i32,
    },
    SchedulingLinkCancelled {
        link_id: crate::ids::SchedulingLinkId,
    },
    SchedulingInvitationSent {
        link_id: crate::ids::SchedulingLinkId,
        link_version: i32,
        channel: &'static str,
    },
    SchedulingCalendarSynced {
        event_id: crate::ids::ScheduledEventId,
    },
    SchedulingCalendarConflict {
        event_id: crate::ids::ScheduledEventId,
    },
    SchedulingCalendarSyncFailed {
        event_id: crate::ids::ScheduledEventId,
        reason: &'static str,
    },
    SchedulingProviderEventUnverified {
        event_id: crate::ids::ScheduledEventId,
    },
    SchedulingProviderEventPurged {
        event_id: crate::ids::ScheduledEventId,
    },
    SchedulingProviderEventPurgeFailed {
        event_id: crate::ids::ScheduledEventId,
    },
    SchedulingReminderSent {
        event_id: crate::ids::ScheduledEventId,
        reminder_id: Uuid,
        channel: &'static str,
        /// `sent`, or why it went by email instead.
        outcome: &'static str,
    },
    SchedulingConfirmationSent {
        event_id: crate::ids::ScheduledEventId,
        channel: &'static str,
        /// The pack text that was sent.
        message: &'static str,
    },
    WebhookEndpointCreated,
    /// The names of the changed fields, never a value.
    WebhookEndpointUpdated {
        fields: Vec<&'static str>,
    },
    WebhookEndpointDeleted,
    WebhookEndpointSecretRotated,
    WebhookEndpointTestSent {
        delivery_id: WebhookDeliveryId,
    },
    WebhookDeliveryRedelivered {
        delivery_id: WebhookDeliveryId,
        redelivery_of: WebhookDeliveryId,
    },
    /// A commit ended. The status it ended with, never a count of the file's content.
    ImportFinished {
        status: &'static str,
    },
    /// A person confirmed an import: the version of the text they checked (importer spec §7.6).
    ImportConfirmed {
        version: i32,
    },
    /// A person reviewed a suspected spam cluster (analytics and spam spec §8.6): counts and
    /// IDs only.
    SpamClusterReviewed {
        cluster_id: crate::ids::SpamClusterId,
        decision: crate::spam::model::ReviewDecision,
        rejected_count: i32,
        kept_count: i32,
        bulk_move_ids: Vec<Uuid>,
    },
    /// The detector made or grew a suspected spam cluster: its totals and reasons only, no
    /// member.
    SpamClusterDetected {
        members: i32,
        candidates: i32,
        jobs: i32,
        reasons: Vec<String>,
    },
}

impl AuditEvent {
    pub fn action(&self) -> AuditAction {
        match self {
            Self::SchedulingPreferencesUpdated => AuditAction::SchedulingPreferencesUpdated,
            Self::SchedulingPoolCreated { .. } => AuditAction::SchedulingPoolCreated,
            Self::SchedulingPoolUpdated { .. } => AuditAction::SchedulingPoolUpdated,
            Self::SchedulingPoolArchived { .. } => AuditAction::SchedulingPoolArchived,
            Self::SchedulingCalendarConnected { .. } => AuditAction::SchedulingCalendarConnected,
            Self::SchedulingCalendarDisconnected { .. } => {
                AuditAction::SchedulingCalendarDisconnected
            }
            Self::SchedulingCalendarNeedsReconnect { .. } => {
                AuditAction::SchedulingCalendarNeedsReconnect
            }
            Self::SchedulingBooked { .. } => AuditAction::SchedulingBooked,
            Self::InterviewCreated { .. } => AuditAction::InterviewCreated,
            Self::InterviewSpeakersSet { .. } => AuditAction::InterviewSpeakersSet,
            Self::InterviewRecordingAdded { .. } => AuditAction::InterviewRecordingAdded,
            Self::InterviewRecordingDeleted { .. } => AuditAction::InterviewRecordingDeleted,
            Self::InterviewPurged { .. } => AuditAction::InterviewPurged,
            Self::InterviewDeleted { .. } => AuditAction::InterviewDeleted,
            Self::SchedulingRescheduled { .. } => AuditAction::SchedulingRescheduled,
            Self::SchedulingLinkCreated { .. } => AuditAction::SchedulingLinkCreated,
            Self::SchedulingLinkResent { .. } => AuditAction::SchedulingLinkResent,
            Self::SchedulingLinkShared { .. } => AuditAction::SchedulingLinkShared,
            Self::SchedulingLinkCancelled { .. } => AuditAction::SchedulingLinkCancelled,
            Self::SchedulingInvitationSent { .. } => AuditAction::SchedulingInvitationSent,
            Self::SchedulingCalendarSynced { .. } => AuditAction::SchedulingCalendarSynced,
            Self::SchedulingCalendarConflict { .. } => AuditAction::SchedulingCalendarConflict,
            Self::SchedulingCalendarSyncFailed { .. } => AuditAction::SchedulingCalendarSyncFailed,
            Self::SchedulingProviderEventUnverified { .. } => {
                AuditAction::SchedulingProviderEventUnverified
            }
            Self::SchedulingProviderEventPurged { .. } => {
                AuditAction::SchedulingProviderEventPurged
            }
            Self::SchedulingProviderEventPurgeFailed { .. } => {
                AuditAction::SchedulingProviderEventPurgeFailed
            }
            Self::SchedulingConfirmationSent { .. } => AuditAction::SchedulingConfirmationSent,
            Self::SchedulingReminderSent { .. } => AuditAction::SchedulingReminderSent,
            Self::WebhookEndpointCreated => AuditAction::WebhookEndpointCreated,
            Self::WebhookEndpointUpdated { .. } => AuditAction::WebhookEndpointUpdated,
            Self::WebhookEndpointDeleted => AuditAction::WebhookEndpointDeleted,
            Self::WebhookEndpointSecretRotated => AuditAction::WebhookEndpointSecretRotated,
            Self::WebhookEndpointTestSent { .. } => AuditAction::WebhookEndpointTestSent,
            Self::WebhookDeliveryRedelivered { .. } => AuditAction::WebhookDeliveryRedelivered,
            Self::ImportFinished { .. } => AuditAction::ImportFinished,
            Self::ImportConfirmed { .. } => AuditAction::ImportConfirmed,
            Self::SpamClusterReviewed { .. } => AuditAction::SpamClusterReviewed,
            Self::SpamClusterDetected { .. } => AuditAction::SpamClusterDetected,
            Self::CandidateCreated => AuditAction::CandidateCreated,
            Self::JobCreated => AuditAction::JobCreated,
            Self::JobValidThroughChanged { .. } => AuditAction::JobValidThroughChanged,
            Self::MessagingAccountCreated { .. } => AuditAction::MessagingAccountCreated,
            Self::MessagingAccountUpdated { .. } => AuditAction::MessagingAccountUpdated,
            Self::MessagingAccountDisabled => AuditAction::MessagingAccountDisabled,
            Self::ScreeningQuestionsUpdated { .. } => AuditAction::ScreeningQuestionsUpdated,
            Self::AssessmentTemplateCreated => AuditAction::AssessmentTemplateCreated,
            Self::AssessmentTemplateUpdated { .. } => AuditAction::AssessmentTemplateUpdated,
            Self::AssessmentTemplateArchived => AuditAction::AssessmentTemplateArchived,
            Self::Assessment { action, .. } => match action {
                AssessmentAction::Sent => AuditAction::AssessmentSent,
                AssessmentAction::Resent => AuditAction::AssessmentResent,
                AssessmentAction::Cancelled | AssessmentAction::RecipientChanged => {
                    AuditAction::AssessmentCancelled
                }
                AssessmentAction::Voided => AuditAction::AssessmentVoided,
                AssessmentAction::LinkShared => AuditAction::AssessmentLinkShared,
                AssessmentAction::Started => AuditAction::AssessmentStarted,
                AssessmentAction::Submitted | AssessmentAction::TimedOut => {
                    AuditAction::AssessmentFinalized
                }
                AssessmentAction::InvitationEmailSent => AuditAction::AssessmentInvitationEmailSent,
            },
            Self::JobIdealDiscProfileChanged => AuditAction::JobIdealDiscProfileChanged,
            Self::JobMatchSettingsUpdated { .. } => AuditAction::JobMatchSettingsUpdated,
            Self::ScreeningStarted { .. } => AuditAction::ScreeningStarted,
            Self::CareerSiteRevisionCreated { .. } => AuditAction::CareerSiteRevisionCreated,
            Self::CareerSitePublished { .. } => AuditAction::CareerSitePublished,
            Self::CareerSiteAiGenerated { .. } => AuditAction::CareerSiteAiGenerated,
            Self::PipelineStageCreated { .. } => AuditAction::PipelineStageCreated,
            Self::PipelineStageUpdated { .. } => AuditAction::PipelineStageUpdated,
            Self::PipelineStageArchived { .. } => AuditAction::PipelineStageArchived,
            Self::ApplicationCreated { .. } => AuditAction::ApplicationCreated,
            Self::ApplicationResubmitted { .. } => AuditAction::ApplicationResubmitted,
            Self::ApplicationSubmissionConfirmed { .. } => {
                AuditAction::ApplicationSubmissionConfirmed
            }
            Self::ApplicationSubmissionDropped { .. } => AuditAction::ApplicationSubmissionDropped,
            Self::ApplicationSubmissionsErased { .. } => AuditAction::ApplicationSubmissionsErased,
            Self::TalentPoolSubmissionConfirmed { .. } => {
                AuditAction::TalentPoolSubmissionConfirmed
            }
            Self::TalentPoolSubmissionDropped { .. } => AuditAction::TalentPoolSubmissionDropped,
            Self::ConsentGrantedByConfirmation { .. } => AuditAction::ConsentGranted,
            Self::ApplicationStageMoved { .. } => AuditAction::ApplicationStageMoved,
            Self::AutomationEmailSent { .. } => AuditAction::AutomationEmailSent,
            Self::ScorecardPanelChanged { .. } => AuditAction::ScorecardPanelChanged,
            Self::ScorecardSubmitted { .. } => AuditAction::ScorecardSubmitted,
            Self::JobAiDraftGenerated { .. } => AuditAction::JobAiDraftGenerated,
            Self::JobSubmitted { .. } => AuditAction::JobSubmitted,
            Self::JobWithdrawn { .. } => AuditAction::JobWithdrawn,
            Self::JobApproved { .. } => AuditAction::JobApproved,
            Self::JobRejected { .. } => AuditAction::JobRejected,
            Self::JobUnpublished => AuditAction::JobUnpublished,
            Self::JobClosed { .. } => AuditAction::JobClosed,
            Self::JobOpeningFilled { .. } => AuditAction::JobOpeningFilled,
            Self::JobOpeningCancelled { .. } => AuditAction::JobOpeningCancelled,
            Self::JobOpeningReopened { .. } => AuditAction::JobOpeningReopened,
            Self::JobFilled => AuditAction::JobFilled,
            Self::OfferCreated { .. } => AuditAction::OfferCreated,
            Self::OfferUpdated { .. } => AuditAction::OfferUpdated,
            Self::OfferSubmitted { .. } => AuditAction::OfferSubmitted,
            Self::OfferApproved { .. } => AuditAction::OfferApproved,
            Self::OfferRejected { .. } => AuditAction::OfferRejected,
            Self::OfferRecalled { .. } => AuditAction::OfferRecalled,
            Self::OfferReopened { .. } => AuditAction::OfferReopened,
            Self::OfferWithdrawn { .. } => AuditAction::OfferWithdrawn,
            Self::SchedulingCancelled { .. } => AuditAction::SchedulingCancelled,
            Self::OfferSent { .. } => AuditAction::OfferSent,
            Self::OfferResent { .. } => AuditAction::OfferResent,
            Self::OfferShared { .. } => AuditAction::OfferShared,
            Self::OfferEmailSent { .. } => AuditAction::OfferEmailSent,
            Self::OfferViewed { .. } => AuditAction::OfferViewed,
            Self::OfferAccepted { .. } => AuditAction::OfferAccepted,
            Self::OfferDeclined { .. } => AuditAction::OfferDeclined,
            Self::OutreachLinkKeyRevoked { .. } => AuditAction::OutreachLinkKeyRevoked,
            Self::OutreachProfileImported { .. } => AuditAction::OutreachProfileImported,
            Self::OutreachProspectAdded { .. } => AuditAction::OutreachProspectAdded,
            Self::OutreachProspectDismissed { .. } => AuditAction::OutreachProspectDismissed,
            Self::OutreachSequenceCreated { .. } => AuditAction::OutreachSequenceCreated,
            Self::OutreachSequenceUpdated { .. } => AuditAction::OutreachSequenceUpdated,
            Self::OutreachSequenceActivated { .. } => AuditAction::OutreachSequenceActivated,
            Self::OutreachSequenceArchived { .. } => AuditAction::OutreachSequenceArchived,
            Self::CandidateUpdated { .. } => AuditAction::CandidateUpdated,
            Self::CandidateContactKeyChanged { .. } => AuditAction::CandidateContactKeyChanged,
            Self::PrivacyNoticeSent { .. } => AuditAction::PrivacyNoticeSent,
            Self::PrivacyNoticeAmbiguous { .. } => AuditAction::PrivacyNoticeAmbiguous,
            Self::PrivacyNoticeUndelivered { .. } => AuditAction::PrivacyNoticeUndelivered,
            Self::PrivacyNoticeReopened { .. } => AuditAction::PrivacyNoticeReopened,
            Self::PrivacyNoticeRecorded { .. } => AuditAction::PrivacyNoticeRecorded,
            Self::CandidatePhoneEnrolled { .. } => AuditAction::CandidatePhoneEnrolled,
            Self::PortalRecoveryCodeSent { .. } => AuditAction::PortalRecoveryCodeSent,
            Self::KeyNoticeSent { .. } => AuditAction::KeyNoticeSent,
            Self::KeyNoticeUndelivered { .. } => AuditAction::KeyNoticeUndelivered,
            Self::KeyNoticeAmbiguous { .. } => AuditAction::KeyNoticeAmbiguous,
            Self::ConsentGranted { .. } | Self::ScreeningConsentGranted { .. } => {
                AuditAction::ConsentGranted
            }
            Self::ScreeningStatusChanged { .. } => AuditAction::ScreeningStatusChanged,
            Self::ScreeningCancelled { .. } => AuditAction::ScreeningCancelled,
            Self::ScreeningRecipientConfirmed { .. } => AuditAction::ScreeningRecipientConfirmed,
            Self::ScreeningAudioAccessed { .. } => AuditAction::ScreeningAudioAccessed,
            Self::ScreeningConsentWithdrawn { .. } => AuditAction::ConsentWithdrawn,
            Self::MessagingMessageSent { .. } => AuditAction::MessagingMessageSent,
            Self::ConsentWithdrawn { .. } => AuditAction::ConsentWithdrawn,
            Self::ConsentExpired { .. } => AuditAction::ConsentExpired,
            Self::PortalLinkSent { .. } => AuditAction::PortalLinkSent,
            Self::PortalLinkSendUnknown { .. } => AuditAction::PortalLinkSendUnknown,
            Self::PortalSignedIn { .. } | Self::PortalSignedInByCode { .. } => {
                AuditAction::PortalSignedIn
            }
            Self::AiSkippedNoConsent { .. } => AuditAction::AiSkippedNoConsent,
            Self::AiDiscardedConsentChanged { .. } => AuditAction::AiDiscardedConsentChanged,
            Self::AiDiscardedSuperseded { .. } => AuditAction::AiDiscardedSuperseded,
            Self::AiFailedAfterCall { .. } => AuditAction::AiFailedAfterCall,
            Self::AiAuditChainVerified { .. } => AuditAction::AiAuditChainVerified,
            Self::ExportStarted { .. } => AuditAction::ExportStarted,
            Self::TalentPoolSearched { .. } => AuditAction::TalentPoolSearched,
            Self::TalentPoolKeyLookedUp { .. } => AuditAction::TalentPoolKeyLookedUp,
            Self::TalentRediscoveryCompleted { .. } => AuditAction::TalentRediscoveryCompleted,
            Self::RediscoverySuggestionAdded { .. } => AuditAction::RediscoverySuggestionAdded,
            Self::RediscoverySuggestionDismissed { .. } => {
                AuditAction::RediscoverySuggestionDismissed
            }
            Self::ExportGenerated { .. } => AuditAction::ExportGenerated,
            Self::ExportRedelivered { .. } => AuditAction::ExportRedelivered,
            Self::ComplianceExportGenerated { .. } => AuditAction::ComplianceExportGenerated,
            Self::PrivacyRequestCreated { .. } | Self::PrivacyRequestRecorded { .. } => {
                AuditAction::PrivacyRequestCreated
            }
            Self::PrivacyRequestIdentityChecked { .. } => {
                AuditAction::PrivacyRequestIdentityChecked
            }
            Self::PrivacyRequestResolved { .. } => AuditAction::PrivacyRequestResolved,
            Self::ErasureScheduled { .. } => AuditAction::ErasureScheduled,
            Self::ErasureCompleted { .. } => AuditAction::ErasureCompleted,
            Self::RetentionAnonymized { .. } => AuditAction::RetentionAnonymized,
            Self::BusinessUnitRetentionChanged { .. } => AuditAction::BusinessUnitRetentionChanged,
            Self::ConsentWithdrawnByStaff { .. } => AuditAction::ConsentWithdrawn,
            Self::CodeChannelCeilingChanged { .. } => AuditAction::CodeChannelCeilingChanged,
            Self::CodeChannelCeilingRaisedToday { .. } => {
                AuditAction::CodeChannelCeilingRaisedToday
            }
            Self::ConfirmationEmailCeilingReached => AuditAction::ConfirmationEmailCeilingReached,
            Self::ConfirmationEmailCeilingChanged { .. } => {
                AuditAction::ConfirmationEmailCeilingChanged
            }
            Self::CandidateDocumentDownloaded { .. } => AuditAction::CandidateDocumentDownloaded,
            Self::CandidateDocumentUploaded { .. } => AuditAction::CandidateDocumentUploaded,
            Self::ApplicationResumeDocumentSelected { .. } => {
                AuditAction::ApplicationResumeDocumentSelected
            }
            Self::ResumeParseRequested { .. } => AuditAction::ResumeParseRequested,
            Self::InboundEmailReceived { .. } => AuditAction::InboundEmailReceived,
            Self::InboundEmailRefused { .. } => AuditAction::InboundEmailRefused,
            Self::CandidateDocumentReviewed { .. } => AuditAction::CandidateDocumentReviewed,
            Self::McpKeyCreated { .. } => AuditAction::McpKeyCreated,
            Self::McpKeyRevoked { .. } => AuditAction::McpKeyRevoked,
            Self::McpGateProposalCreated { .. } => AuditAction::McpGateProposalCreated,
            Self::CandidateDossierRead { .. } => AuditAction::CandidateDossierRead,
        }
    }

    /// The `details` column.
    pub fn details(&self) -> Value {
        match self {
            Self::SchedulingPreferencesUpdated => json!({}),
            Self::SchedulingPoolCreated {
                pool_id,
                member_user_ids,
            } => json!({ "pool_id": pool_id, "member_user_ids": member_user_ids }),
            Self::SchedulingPoolUpdated {
                pool_id,
                fields,
                added_user_ids,
                removed_user_ids,
            } => json!({
                "pool_id": pool_id,
                "fields": fields,
                "added_user_ids": added_user_ids,
                "removed_user_ids": removed_user_ids,
            }),
            Self::SchedulingPoolArchived { pool_id } => json!({ "pool_id": pool_id }),
            Self::SchedulingCalendarConnected { connection_id } => {
                json!({ "connection_id": connection_id })
            }
            Self::SchedulingCalendarDisconnected { connection_id, by } => json!({
                "connection_id": connection_id,
                "by": match by {
                    CalendarDisconnectedBy::User => "self",
                    CalendarDisconnectedBy::Admin => "admin",
                    CalendarDisconnectedBy::Reconnect => "reconnect",
                },
            }),
            Self::SchedulingCalendarNeedsReconnect {
                connection_id,
                reason,
            } => json!({ "connection_id": connection_id, "reason": reason.as_str() }),
            Self::SchedulingLinkCreated {
                link_id,
                application_id,
            } => json!({ "link_id": link_id, "application_id": application_id }),
            Self::SchedulingLinkResent {
                link_id,
                link_version,
            }
            | Self::SchedulingLinkShared {
                link_id,
                link_version,
            } => json!({ "link_id": link_id, "link_version": link_version }),
            Self::SchedulingLinkCancelled { link_id } => json!({ "link_id": link_id }),
            Self::SchedulingInvitationSent {
                link_id,
                link_version,
                channel,
            } => json!({ "link_id": link_id, "link_version": link_version, "channel": channel }),
            Self::WebhookEndpointCreated
            | Self::WebhookEndpointDeleted
            | Self::WebhookEndpointSecretRotated => json!({}),
            Self::WebhookEndpointUpdated { fields } => json!({ "fields": fields }),
            Self::WebhookEndpointTestSent { delivery_id } => json!({ "delivery_id": delivery_id }),
            Self::ImportFinished { status } => json!({ "status": status }),
            Self::ImportConfirmed { version } => json!({ "confirmation_version": version }),
            Self::SpamClusterReviewed {
                cluster_id,
                decision,
                rejected_count,
                kept_count,
                bulk_move_ids,
            } => json!({
                "cluster_id": cluster_id.as_uuid(),
                "decision": decision,
                "rejected_count": rejected_count,
                "kept_count": kept_count,
                "bulk_move_ids": bulk_move_ids,
            }),
            Self::SpamClusterDetected {
                members,
                candidates,
                jobs,
                reasons,
            } => json!({
                "members": members,
                "candidates": candidates,
                "jobs": jobs,
                "reasons": reasons,
            }),
            Self::WebhookDeliveryRedelivered {
                delivery_id,
                redelivery_of,
            } => json!({ "delivery_id": delivery_id, "redelivery_of": redelivery_of }),
            Self::CandidateCreated
            | Self::JobCreated
            | Self::MessagingAccountDisabled
            | Self::AssessmentTemplateCreated
            | Self::AssessmentTemplateArchived
            | Self::JobIdealDiscProfileChanged => json!({}),
            Self::AssessmentTemplateUpdated { fields } => json!({ "fields": fields }),
            Self::Assessment { action, submission } => {
                let mut details = json!({ "submission_id": submission });
                match action {
                    AssessmentAction::Submitted => details["status"] = json!("submitted"),
                    AssessmentAction::TimedOut => details["status"] = json!("timed_out"),
                    AssessmentAction::RecipientChanged => {
                        details["reason"] = json!("recipient_changed")
                    }
                    _ => {}
                }
                details
            }
            Self::MessagingAccountCreated { kind } => json!({ "kind": kind }),
            Self::MessagingAccountUpdated { fields } => json!({ "fields": fields }),
            Self::ScreeningQuestionsUpdated { job_id, questions } => {
                json!({ "job_id": job_id, "questions": questions })
            }
            Self::JobMatchSettingsUpdated { job_id, old, new } => {
                json!({ "job_id": job_id, "old": old, "new": new })
            }
            Self::ScreeningStarted {
                session_id,
                application_id,
                channel,
                contact_permission,
            } => json!({
                "session_id": session_id,
                "application_id": application_id,
                "channel": channel,
                "contact_permission": contact_permission,
            }),
            Self::ScreeningStatusChanged {
                session_id,
                from,
                to,
                end_reason,
            } => json!({
                "session_id": session_id,
                "from": from,
                "to": to,
                "end_reason": end_reason,
            }),
            Self::ScreeningCancelled { session_id } => json!({ "session_id": session_id }),
            Self::ScreeningAudioAccessed { message_id } => json!({ "message_id": message_id }),
            Self::ScreeningRecipientConfirmed {
                session_id,
                candidate_id,
                confirmed_by,
            } => json!({
                "session_id": session_id,
                "candidate_id": candidate_id,
                "confirmed_by": confirmed_by,
            }),
            Self::ScreeningConsentWithdrawn {
                purpose,
                consent_id,
                notice_version,
            } => json!({
                "purpose": purpose.to_string(),
                "consent_id": consent_id,
                "notice_version": notice_version,
            }),
            Self::MessagingMessageSent {
                session_id,
                message_id,
                role,
                outcome,
            } => json!({
                "session_id": session_id,
                "message_id": message_id,
                "role": role,
                "outcome": outcome,
            }),
            Self::ScreeningConsentGranted {
                purpose,
                consent_id,
                notice_version,
                session_id,
            } => json!({
                "purpose": purpose.to_string(),
                "consent_id": consent_id,
                "notice_version": notice_version,
                "session_id": session_id,
            }),
            Self::CareerSiteRevisionCreated { revision_id, kind } => {
                json!({ "revision_id": revision_id, "kind": kind.as_str() })
            }
            Self::CareerSitePublished {
                revision_id,
                previous_revision_id,
            } => {
                json!({ "revision_id": revision_id, "previous_revision_id": previous_revision_id })
            }
            Self::CareerSiteAiGenerated {
                provider,
                model,
                usage_record_id,
                outcome,
            } => json!({
                "llm_purpose": crate::career_site::generate::PURPOSE,
                "provider": provider,
                "model": model,
                "usage_record_id": usage_record_id,
                "outcome": outcome,
            }),
            Self::PipelineStageCreated { stage_id } | Self::PipelineStageArchived { stage_id } => {
                json!({ "stage_id": stage_id })
            }
            Self::PipelineStageUpdated {
                stage_id,
                changed_fields,
            } => {
                json!({ "stage_id": stage_id, "changed_fields": changed_fields })
            }
            Self::ApplicationCreated {
                application_id,
                job_id,
                source,
            } => {
                json!({ "application_id": application_id, "job_id": job_id, "source": source })
            }
            Self::ApplicationResubmitted {
                application_id,
                job_id,
            } => {
                json!({ "application_id": application_id, "job_id": job_id })
            }
            Self::ApplicationSubmissionConfirmed {
                application_id,
                job_id,
                confirmed_via,
                source,
                referral_link_id,
            } => {
                let mut details = json!({
                    "application_id": application_id,
                    "job_id": job_id,
                    "confirmed_via": confirmed_via,
                });
                if let Some(source) = source {
                    details["source"] = json!(source);
                    details["referral_link_id"] = json!(referral_link_id);
                }
                details
            }
            Self::ApplicationSubmissionDropped { job_id, reason } => {
                json!({ "job_id": job_id, "reason": reason })
            }
            Self::ApplicationSubmissionsErased { count } => json!({ "count": count }),
            Self::TalentPoolSubmissionConfirmed { confirmed_via } => {
                json!({ "confirmed_via": confirmed_via })
            }
            Self::TalentPoolSubmissionDropped { reason } => json!({ "reason": reason }),
            Self::ConsentGrantedByConfirmation {
                purpose,
                consent_id,
                notice_version,
            } => json!({
                "purpose": purpose.as_str(),
                "consent_id": consent_id,
                "notice_version": notice_version,
                "source": "application_form",
            }),
            Self::AutomationEmailSent {
                run_id,
                transition_id,
                automation_id,
                outcome,
            } => json!({
                "run_id": run_id, "transition_id": transition_id, "automation_id": automation_id, "outcome": outcome,
            }),
            Self::ScorecardPanelChanged {
                application_id,
                stage_id,
                added,
                removed,
            } => {
                json!({ "application_id": application_id, "stage_id": stage_id, "added": added, "removed": removed })
            }
            Self::ScorecardSubmitted {
                application_id,
                stage_id,
                submission_id,
            } => {
                json!({ "application_id": application_id, "stage_id": stage_id, "submission_id": submission_id })
            }
            Self::ApplicationStageMoved {
                application_id,
                job_id,
                from_stage_id,
                to_stage_id,
                bulk_move_id,
            } => {
                json!({
                    "application_id": application_id, "job_id": job_id, "from_stage_id": from_stage_id,
                    "to_stage_id": to_stage_id, "bulk_move_id": bulk_move_id,
                })
            }
            Self::JobAiDraftGenerated {
                provider,
                model,
                prompt_version,
                usage_record_id,
                outcome,
                finding_rule_ids,
            } => json!({
                "llm_purpose": crate::jobs::architect::PURPOSE,
                "provider": provider,
                "model": model,
                "prompt_version": prompt_version,
                "usage_record_id": usage_record_id,
                "outcome": outcome,
                "finding_rule_ids": finding_rule_ids,
            }),
            Self::JobUnpublished | Self::JobFilled => json!({}),
            Self::JobSubmitted {
                approval_id,
                headcount,
                rules_version,
                warning_rule_ids,
            } => json!({
                "approval_id": approval_id,
                "headcount": headcount,
                "rules_version": rules_version,
                "warning_rule_ids": warning_rule_ids,
            }),
            Self::JobWithdrawn { approval_id } => json!({ "approval_id": approval_id }),
            Self::JobRejected {
                approval_id,
                confirmation,
            } => confirmed(json!({ "approval_id": approval_id }), *confirmation),
            Self::CandidateDossierRead { sections } => json!({ "sections": sections }),
            Self::McpGateProposalCreated {
                proposal_id,
                gate,
                subject_id,
                decision,
                via_api_key_id,
            } => {
                let mut details = json!({
                    "proposal_id": proposal_id.as_uuid(),
                    "gate": gate.as_str(),
                    "subject_id": subject_id,
                    "decision": decision.as_str(),
                });
                match via_api_key_id {
                    Some(key) => details["via_api_key_id"] = json!(key.as_uuid()),
                    None => details["via"] = json!("mcp"),
                }
                details
            }
            Self::JobApproved {
                approval_id,
                headcount,
                rules_version,
                warning_rule_ids,
                self_approved,
                confirmation,
            } => confirmed(
                json!({
                    "approval_id": approval_id,
                    "headcount": headcount,
                    "rules_version": rules_version,
                    "warning_rule_ids": warning_rule_ids,
                    "self_approved": self_approved,
                }),
                *confirmation,
            ),
            Self::JobClosed {
                previous_status,
                cancelled_openings,
            } => json!({
                "previous_status": previous_status.as_str(),
                "cancelled_openings": cancelled_openings,
            }),
            Self::JobOpeningFilled { opening_id }
            | Self::JobOpeningCancelled { opening_id }
            | Self::JobOpeningReopened { opening_id } => json!({ "opening_id": opening_id }),
            Self::OfferCreated { offer_id }
            | Self::OfferRecalled { offer_id }
            | Self::OfferReopened { offer_id } => json!({ "offer_id": offer_id }),
            Self::OfferUpdated { offer_id, fields } => {
                json!({ "offer_id": offer_id, "fields": fields })
            }
            Self::OfferSubmitted {
                offer_id,
                revision,
                approver_user_ids,
            } => json!({
                "offer_id": offer_id, "revision": revision,
                "approver_user_ids": approver_user_ids,
            }),
            Self::OfferApproved {
                offer_id,
                revision,
                self_approved,
            } => json!({
                "offer_id": offer_id, "revision": revision, "self_approved": self_approved,
            }),
            Self::OfferRejected { offer_id, revision } => {
                json!({ "offer_id": offer_id, "revision": revision })
            }
            Self::OfferWithdrawn { offer_id, reason } => {
                json!({ "offer_id": offer_id, "reason": reason })
            }
            Self::InterviewCreated { interview_id }
            | Self::InterviewSpeakersSet { interview_id }
            | Self::InterviewRecordingAdded { interview_id }
            | Self::InterviewRecordingDeleted { interview_id }
            | Self::InterviewPurged { interview_id }
            | Self::InterviewDeleted { interview_id } => {
                json!({ "interview_id": interview_id })
            }
            Self::SchedulingBooked {
                event_id,
                link_id,
                interviewer_user_id,
                pool_id,
                reminder_channel,
                consent_text,
            } => json!({
                "event_id": event_id,
                "link_id": link_id,
                "interviewer_user_id": interviewer_user_id,
                "pool_id": pool_id,
                "reminder_channel": reminder_channel,
                "consent_text": consent_text,
            }),
            Self::SchedulingCalendarSynced { event_id }
            | Self::SchedulingCalendarConflict { event_id }
            | Self::SchedulingProviderEventUnverified { event_id }
            | Self::SchedulingProviderEventPurged { event_id }
            | Self::SchedulingProviderEventPurgeFailed { event_id } => {
                json!({ "event_id": event_id })
            }
            Self::SchedulingCalendarSyncFailed { event_id, reason } => {
                json!({ "event_id": event_id, "reason": reason })
            }
            Self::SchedulingReminderSent {
                event_id,
                reminder_id,
                channel,
                outcome,
            } => json!({
                "event_id": event_id,
                "reminder_id": reminder_id,
                "channel": channel,
                "outcome": outcome,
            }),
            Self::SchedulingConfirmationSent {
                event_id,
                channel,
                message,
            } => json!({ "event_id": event_id, "channel": channel, "message": message }),
            Self::SchedulingRescheduled { event_id, link_id } => {
                json!({ "event_id": event_id, "link_id": link_id })
            }
            Self::SchedulingCancelled { event_id, by } => {
                json!({ "event_id": event_id, "by": by })
            }
            Self::OfferSent {
                offer_id,
                link_version,
                recipient_changed_since_approval,
            }
            | Self::OfferResent {
                offer_id,
                link_version,
                recipient_changed_since_approval,
            } => json!({
                "offer_id": offer_id, "link_version": link_version,
                "recipient_changed_since_approval": recipient_changed_since_approval,
            }),
            Self::OfferShared {
                offer_id,
                share_grant_id,
            } => json!({ "offer_id": offer_id, "share_grant_id": share_grant_id }),
            Self::OfferEmailSent {
                offer_id,
                email_id,
                kind,
            } => json!({ "offer_id": offer_id, "email_id": email_id, "kind": kind }),
            Self::OfferViewed {
                offer_id,
                link_version,
            } => json!({ "offer_id": offer_id, "link_version": link_version }),
            Self::OfferAccepted {
                offer_id,
                link_version,
                answer_proof,
            }
            | Self::OfferDeclined {
                offer_id,
                link_version,
                answer_proof,
            } => json!({
                "offer_id": offer_id, "link_version": link_version, "answer_proof": answer_proof
            }),
            Self::OutreachLinkKeyRevoked { key_id, backstops } => {
                json!({"key_id":key_id,"backstops":backstops})
            }
            Self::OutreachProfileImported {
                job_id,
                prospect_id,
                candidate_created,
                basis,
                citation,
                pack,
                version,
                fields,
            } => {
                json!({"job_id":job_id,"prospect_id":prospect_id,"candidate_created":candidate_created,"lawful_basis":{"basis":basis,"citation":citation,"pack":pack,"version":version},"fields":fields})
            }
            Self::OutreachProspectAdded {
                prospect_id,
                job_id,
            } => json!({"job_id":job_id,"prospect_id":prospect_id}),
            Self::OutreachProspectDismissed {
                prospect_id,
                job_id,
            } => json!({"job_id":job_id,"prospect_id":prospect_id}),
            Self::OutreachSequenceCreated {
                sequence_id,
                job_id,
                fields,
            } => json!({"job_id":job_id,"sequence_id":sequence_id,"fields":fields}),
            Self::OutreachSequenceUpdated {
                sequence_id,
                job_id,
                fields,
            } => json!({"job_id":job_id,"sequence_id":sequence_id,"fields":fields}),
            Self::OutreachSequenceActivated {
                sequence_id,
                job_id,
                fields,
            } => json!({"job_id":job_id,"sequence_id":sequence_id,"fields":fields}),
            Self::OutreachSequenceArchived {
                sequence_id,
                job_id,
                fields,
            } => json!({"job_id":job_id,"sequence_id":sequence_id,"fields":fields}),
            Self::CandidateUpdated { fields } => {
                let mut detail =
                    json!({ "fields": fields.iter().map(|f| f.as_str()).collect::<Vec<_>>() });
                // Who changed where the candidate's links go (offers spec §7.6, **Who signs**).
                if fields.contains(&CandidateField::Email) {
                    detail["email_changed"] = json!(true);
                }
                detail
            }
            Self::CandidateContactKeyChanged { key, change } => {
                json!({ "key": key.as_str(), "change": change.as_str() })
            }
            Self::PrivacyNoticeSent { channel } | Self::PrivacyNoticeAmbiguous { channel } => {
                json!({ "channel": channel })
            }
            Self::PrivacyNoticeUndelivered { outcome } => json!({ "outcome": outcome.as_str() }),
            Self::PrivacyNoticeReopened { address } => json!({ "address": address.as_str() }),
            Self::PrivacyNoticeRecorded { received_via }
            | Self::CandidatePhoneEnrolled {
                received_via,
                received_on: None,
            } => json!({ "received_via": received_via.as_str() }),
            Self::CandidatePhoneEnrolled {
                received_via,
                received_on: Some(received_on),
            }
            | Self::PortalRecoveryCodeSent {
                received_via,
                received_on,
            } => json!({
                "received_via": received_via.as_str(),
                "received_on": received_on.to_string(),
            }),
            Self::KeyNoticeSent { key, channel } => {
                json!({ "key": key.as_str(), "channel": channel })
            }
            Self::KeyNoticeAmbiguous { key } => json!({ "key": key.as_str() }),
            Self::KeyNoticeUndelivered { key, reason } => {
                json!({ "key": key.as_str(), "reason": reason.as_str() })
            }
            Self::ConsentGranted {
                purpose,
                consent_id,
                notice_version,
                portal_session_id,
            } => json!({
                "purpose": purpose.as_str(),
                "consent_id": consent_id,
                "notice_version": notice_version,
                "portal_session_id": portal_session_id,
            }),
            Self::ConsentWithdrawn {
                purpose,
                consent_id,
                notice_version,
                portal_session_id,
            } => json!({
                "purpose": purpose.as_str(),
                "consent_id": consent_id,
                "notice_version": notice_version,
                "portal_session_id": portal_session_id,
            }),
            Self::PortalLinkSent { link_id, reason }
            | Self::PortalLinkSendUnknown { link_id, reason } => {
                json!({ "link_id": link_id, "reason": reason.as_str() })
            }
            Self::PortalSignedIn {
                portal_session_id,
                link_id,
            } => json!({ "portal_session_id": portal_session_id, "link_id": link_id }),
            Self::PortalSignedInByCode {
                portal_session_id,
                method,
            } => json!({ "portal_session_id": portal_session_id, "method": method }),
            Self::AiSkippedNoConsent { purpose, feature } => {
                json!({ "purpose": purpose.as_str(), "feature": feature })
            }
            Self::AiDiscardedConsentChanged {
                purpose,
                feature,
                consent_id,
                latest_consent_id,
                call,
            } => {
                let mut details = json!({
                    "purpose": purpose.as_str(),
                    "feature": feature,
                    "consent_id": consent_id,
                    "latest_consent_id": latest_consent_id,
                });
                if let Some(call) = call {
                    call.write(&mut details);
                }
                details
            }
            Self::AiDiscardedSuperseded {
                purpose,
                feature,
                call,
            } => {
                let mut details = json!({ "purpose": purpose.as_str(), "feature": feature });
                call.write(&mut details);
                details
            }
            Self::AiFailedAfterCall {
                feature,
                failure_code,
                provider,
                model,
                call,
            } => {
                let mut details = json!({
                    "feature": feature,
                    "failure_code": failure_code,
                    "provider": provider,
                    "model": model,
                });
                call.write(&mut details);
                details
            }
            Self::AiAuditChainVerified {
                verified,
                entries,
                erased_entries,
                head_chain_seq,
                broken_reason,
                first_broken_entry_id,
            } => json!({
                "verified": verified,
                "entries": entries,
                "erased_entries": erased_entries,
                "head_chain_seq": head_chain_seq,
                "broken_reason": broken_reason,
                "first_broken_entry_id": first_broken_entry_id,
            }),
            Self::ExportStarted {
                request_id,
                session_id,
            } => json!({ "request_id": request_id, "session_id": session_id }),
            Self::ExportGenerated { request_id } | Self::ExportRedelivered { request_id } => {
                json!({ "request_id": request_id })
            }
            Self::RediscoverySuggestionAdded {
                suggestion_id,
                application_id,
                candidate_id,
            } => json!({
                "suggestion_id": suggestion_id,
                "application_id": application_id,
                "candidate_id": candidate_id,
            }),
            Self::RediscoverySuggestionDismissed {
                suggestion_id,
                candidate_id,
            } => json!({
                "suggestion_id": suggestion_id,
                "candidate_id": candidate_id,
            }),
            Self::TalentPoolKeyLookedUp {
                key_kinds,
                candidate_ids,
            } => json!({
                "key_kinds": key_kinds.iter().map(|kind| kind.as_str()).collect::<Vec<_>>(),
                "candidate_ids": candidate_ids,
            }),
            Self::TalentRediscoveryCompleted {
                run_id,
                status,
                semantic,
            } => json!({
                "run_id": run_id,
                "status": status,
                "semantic": semantic,
            }),
            Self::TalentPoolSearched {
                kind,
                total,
                candidate_ids,
            } => json!({
                "kind": kind.as_str(),
                "total": total,
                "candidate_ids": candidate_ids,
            }),
            Self::ComplianceExportGenerated { pack, from, to } => json!({
                "pack": pack.as_str(),
                "from": from.to_string(),
                "to": to.to_string(),
            }),
            Self::PrivacyRequestCreated { request_id } => json!({ "request_id": request_id }),
            Self::PrivacyRequestRecorded {
                request_id,
                kind,
                received_via,
                received_on,
            } => json!({
                "request_id": request_id,
                "kind": kind.as_str(),
                "received_via": received_via.as_str(),
                "received_on": received_on.to_string(),
                "requested_by": "staff",
                "identity_checked": true,
            }),
            Self::PrivacyRequestIdentityChecked { request_id, via } => {
                json!({ "request_id": request_id, "identity_confirmed_via": via.as_str() })
            }
            Self::PrivacyRequestResolved { request_id } => json!({ "request_id": request_id }),
            Self::ConsentExpired {
                purpose,
                consent_id,
                grant_id,
                notice_version,
            } => json!({
                "purpose": purpose.as_str(),
                "consent_id": consent_id,
                "grant_id": grant_id,
                "notice_version": notice_version,
            }),
            Self::ErasureScheduled {
                request_id,
                execute_after,
                previous_execute_after,
            } => {
                let mut details =
                    json!({ "request_id": request_id, "execute_after": execute_after.to_string() });
                if let Some(previous) = previous_execute_after {
                    details["previous_execute_after"] = json!(previous.to_string());
                }
                details
            }
            Self::ErasureCompleted {
                request_id,
                objects,
            }
            | Self::RetentionAnonymized {
                request_id,
                objects,
            } => json!({ "request_id": request_id, "objects": objects }),
            Self::ConsentWithdrawnByStaff {
                purpose,
                consent_id,
                notice_version,
                received_via,
                received_on,
            } => json!({
                "purpose": purpose.as_str(),
                "consent_id": consent_id,
                "notice_version": notice_version,
                "received_via": received_via.as_str(),
                "received_on": received_on.to_string(),
                "identity_checked": true,
            }),
            Self::ConfirmationEmailCeilingReached => json!({}),
            Self::ConfirmationEmailCeilingChanged { previous, ceiling } => {
                json!({ "previous": previous, "ceiling": ceiling })
            }
            Self::CandidateDocumentDownloaded { document_id }
            | Self::CandidateDocumentUploaded { document_id } => {
                json!({ "document_id": document_id })
            }
            Self::ApplicationResumeDocumentSelected {
                application_id,
                document_id,
            } => json!({ "application_id": application_id, "document_id": document_id }),
            Self::ResumeParseRequested {
                document_id,
                parse_id,
            } => json!({ "document_id": document_id, "parse_id": parse_id }),
            Self::InboundEmailReceived {
                receipt_id,
                job_id,
                document_ids,
                relay_verified,
            } => json!({
                "receipt_id": receipt_id,
                "job_id": job_id,
                "document_ids": document_ids,
                "review_status": "pending_review",
                "dmarc": relay_verified.then_some("pass"),
            }),
            Self::InboundEmailRefused { reason } => json!({ "reason": reason }),
            Self::CandidateDocumentReviewed {
                document_id,
                decision,
                application_id,
            } => json!({
                "document_id": document_id,
                "decision": decision,
                "application_id": application_id,
            }),
            Self::CodeChannelCeilingChanged { previous, ceiling } => {
                json!({ "previous": previous, "ceiling": ceiling })
            }
            Self::CodeChannelCeilingRaisedToday {
                previous,
                today_ceiling,
            } => json!({ "previous": previous, "today_ceiling": today_ceiling }),
            Self::McpKeyCreated { api_key_id } => {
                json!({ "api_key_id": api_key_id.as_uuid() })
            }
            Self::McpKeyRevoked {
                api_key_id,
                revoked_by,
            } => {
                let mut details = json!({ "api_key_id": api_key_id.as_uuid() });
                if let Some(user) = revoked_by {
                    details["revoked_by"] = json!(user.as_uuid());
                }
                details
            }
            Self::JobValidThroughChanged {
                previous,
                valid_through,
            } => json!({
                "previous": previous.map(|at| at.to_string()),
                "valid_through": valid_through.map(|at| at.to_string()),
            }),
            Self::BusinessUnitRetentionChanged {
                previous_days,
                retention_days,
                candidates,
            } => json!({
                "previous_days": previous_days,
                "retention_days": retention_days,
                "candidates": candidates,
            }),
        }
    }
}

/// A request ID that Veytor generated: a lowercase, hyphenated UUID. Anything else may be text
/// a client chose, so it is never stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceId(String);

impl TraceId {
    /// `Some` only for a lowercase, hyphenated UUID.
    pub fn parse(value: &str) -> Option<Self> {
        let uuid = Uuid::try_parse(value).ok()?;
        let canonical = uuid.hyphenated().to_string();
        (canonical == value).then_some(Self(canonical))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A row to append.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAuditEntry {
    pub business_unit_id: Option<BusinessUnitId>,
    pub actor: Actor,
    pub subject: Subject,
    pub event: AuditEvent,
    pub trace_id: Option<TraceId>,
    pub occurred_at: Timestamp,
}

/// A stored row, as the trail's read API returns it.
#[derive(Debug, Clone, PartialEq)]
pub struct AuditEntry {
    pub id: AuditLogId,
    pub business_unit_id: Option<BusinessUnitId>,
    pub actor: Value,
    pub action: String,
    pub subject: Value,
    pub details: Value,
    pub trace_id: Option<String>,
    pub occurred_at: Timestamp,
}

/// The position after which the next page of the trail starts: newest first, by time and ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditCursor {
    pub occurred_at: Timestamp,
    pub id: AuditLogId,
}

impl AuditCursor {
    /// URL-safe Base64 of the position.
    pub fn encode(self) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!(
            "{}:{}",
            self.occurred_at.as_microsecond(),
            self.id.as_uuid()
        ))
    }

    /// The cursor `text` names, or `None` when it is not one [`AuditCursor::encode`] wrote.
    pub fn decode(text: &str) -> Option<Self> {
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(text)
            .ok()?;
        let text = std::str::from_utf8(&bytes).ok()?;
        let (micros, id) = text.split_once(':')?;
        Some(Self {
            occurred_at: Timestamp::from_microsecond(micros.parse().ok()?).ok()?,
            id: AuditLogId::from_uuid(Uuid::try_parse(id).ok()?),
        })
    }
}

/// The filters of the trail's read API.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditFilter {
    pub subject_kind: Option<String>,
    pub subject_id: Option<Uuid>,
    pub action: Option<AuditAction>,
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn actions_have_unique_dotted_names_that_parse_back() {
        let mut names = std::collections::BTreeSet::new();
        for &action in AuditAction::ALL {
            assert!(names.insert(action.as_str()), "{action}");
            assert!(action.as_str().contains('.'), "{action}");
            assert_eq!(AuditAction::parse(action.as_str()), Some(action));
        }
        assert_eq!(AuditAction::parse("consent.revoked"), None);
    }

    #[test]
    fn actors_round_trip_through_json() {
        for actor in [
            Actor::User(UserId::new()),
            Actor::ApiKey(ApiKeyId::new()),
            Actor::UserViaMcp {
                user: UserId::new(),
                api_key_id: Some(ApiKeyId::new()),
            },
            Actor::UserViaMcp {
                user: UserId::new(),
                api_key_id: None,
            },
            Actor::Candidate(CandidateId::new()),
            Actor::System,
        ] {
            assert_eq!(Actor::from_json(&actor.to_json()), Some(actor));
        }
        assert_eq!(
            Actor::System.to_json(),
            json!({ "kind": "system", "id": null })
        );
    }

    #[test]
    fn only_a_canonical_uuid_is_a_trace_id() {
        let id = Uuid::new_v4().to_string();
        assert_eq!(TraceId::parse(&id).unwrap().as_str(), id);
        for other in [
            "ana@example.com",
            "-",
            "",
            &id.to_uppercase(),
            &Uuid::new_v4().simple().to_string(),
        ] {
            assert_eq!(TraceId::parse(other), None, "{other}");
        }
    }

    proptest! {
        /// Whatever the IDs, details hold only the keys of their action and values that are IDs,
        /// purposes, versions, field names, or reasons.
        #[test]
        fn details_hold_ids_and_closed_values_only(
            version in 1u32..1000,
            purpose in prop::sample::select(Purpose::ALL.to_vec()),
            pack in prop::sample::select(Pack::ALL.to_vec()),
        ) {
            let events = [
                AuditEvent::CandidateCreated,
                AuditEvent::JobCreated,
                AuditEvent::AssessmentTemplateCreated,
                AuditEvent::AssessmentTemplateUpdated { fields: vec!["title"] },
                AuditEvent::AssessmentTemplateArchived,
                AuditEvent::JobIdealDiscProfileChanged,
                AuditEvent::McpKeyCreated { api_key_id: ApiKeyId::new() },
                AuditEvent::McpKeyRevoked { api_key_id: ApiKeyId::new(), revoked_by: Some(UserId::new()) },
                AuditEvent::McpKeyRevoked { api_key_id: ApiKeyId::new(), revoked_by: None },
                AuditEvent::CareerSiteRevisionCreated { revision_id: CareerSiteRevisionId::new(), kind: RevisionKind::Refine },
                AuditEvent::CareerSitePublished { revision_id: CareerSiteRevisionId::new(), previous_revision_id: None },
                AuditEvent::CareerSiteAiGenerated { provider: Some("fake"), model: Some("fake-model".to_owned()), usage_record_id: Uuid::new_v4(), outcome: "success" },
                AuditEvent::CandidateUpdated { fields: vec![CandidateField::Email, CandidateField::Phone] },
                AuditEvent::CandidateContactKeyChanged { key: ContactKey::Phone, change: ContactKeyChange::Changed },
                AuditEvent::PrivacyNoticeSent { channel: "email" },
                AuditEvent::PrivacyNoticeAmbiguous { channel: "email" },
                AuditEvent::PrivacyNoticeUndelivered { outcome: Undelivered::NoAddress },
                AuditEvent::PrivacyNoticeReopened { address: ContactKey::Email },
                AuditEvent::PrivacyNoticeRecorded { received_via: ReceivedVia::PhoneCall },
                AuditEvent::CandidatePhoneEnrolled { received_via: ReceivedVia::InPerson, received_on: None },
                AuditEvent::CandidatePhoneEnrolled { received_via: ReceivedVia::InPerson, received_on: Some(Date::constant(2026, 3, 2)) },
                AuditEvent::PortalRecoveryCodeSent { received_via: ReceivedVia::PhoneCall, received_on: Date::constant(2026, 3, 2) },
                AuditEvent::KeyNoticeSent { key: ContactKey::Phone, channel: "email" },
                AuditEvent::KeyNoticeUndelivered { key: ContactKey::Email, reason: Undelivered::ChannelUnavailable },
                AuditEvent::KeyNoticeAmbiguous { key: ContactKey::Email },
                AuditEvent::ConsentGranted { purpose, consent_id: ConsentId::new(), notice_version: version, portal_session_id: PortalSessionId::new() },
                AuditEvent::ConsentWithdrawn { purpose, consent_id: ConsentId::new(), notice_version: version, portal_session_id: Some(PortalSessionId::new()) },
                AuditEvent::ConsentWithdrawn { purpose, consent_id: ConsentId::new(), notice_version: version, portal_session_id: None },
                AuditEvent::ConsentExpired { purpose, consent_id: ConsentId::new(), grant_id: ConsentId::new(), notice_version: version },
                AuditEvent::ErasureScheduled { request_id: Uuid::new_v4(), execute_after: Timestamp::UNIX_EPOCH, previous_execute_after: None },
                AuditEvent::ErasureCompleted { request_id: Uuid::new_v4(), objects: u64::from(version) },
                AuditEvent::RetentionAnonymized { request_id: Uuid::new_v4(), objects: u64::from(version) },
                AuditEvent::BusinessUnitRetentionChanged { previous_days: None, retention_days: Some(version), candidates: u64::from(version) },
                AuditEvent::PortalLinkSent { link_id: PortalLinkId::new(), reason: LinkReason::SignIn },
                AuditEvent::PortalLinkSendUnknown { link_id: PortalLinkId::new(), reason: LinkReason::SignIn },
                AuditEvent::PortalSignedIn { portal_session_id: PortalSessionId::new(), link_id: PortalLinkId::new() },
                AuditEvent::ExportStarted { request_id: Uuid::new_v4(), session_id: Uuid::new_v4() },
                AuditEvent::ExportGenerated { request_id: Uuid::new_v4() },
                AuditEvent::ExportRedelivered { request_id: Uuid::new_v4() },
                AuditEvent::ComplianceExportGenerated {
                    pack,
                    from: Timestamp::UNIX_EPOCH,
                    to: Timestamp::from_second(i64::from(version)).unwrap(),
                },
                AuditEvent::PrivacyRequestCreated { request_id: Uuid::new_v4() },
                AuditEvent::PrivacyRequestRecorded { request_id: Uuid::new_v4(), kind: RequestKind::Erasure, received_via: ReceivedVia::Letter, received_on: Date::constant(2026, 3, 2) },
                AuditEvent::PrivacyRequestIdentityChecked { request_id: Uuid::new_v4(), via: IdentityConfirmedVia::StaffCheck },
                AuditEvent::PrivacyRequestResolved { request_id: Uuid::new_v4() },
                AuditEvent::ConsentWithdrawnByStaff { purpose, consent_id: ConsentId::new(), notice_version: version, received_via: ReceivedVia::InPerson, received_on: Date::constant(2026, 3, 2) },
                AuditEvent::CodeChannelCeilingChanged { previous: i64::from(version), ceiling: i64::from(version) },
                AuditEvent::CodeChannelCeilingRaisedToday { previous: i64::from(version), today_ceiling: i64::from(version) },
                AuditEvent::ConfirmationEmailCeilingReached,
                AuditEvent::ConfirmationEmailCeilingChanged { previous: i64::from(version), ceiling: i64::from(version) },
                AuditEvent::CandidateDocumentDownloaded { document_id: Uuid::new_v4() },
                AuditEvent::CandidateDocumentUploaded { document_id: Uuid::new_v4() },
                AuditEvent::ApplicationResumeDocumentSelected { application_id: Uuid::new_v4(), document_id: Uuid::new_v4() },
                AuditEvent::ResumeParseRequested { document_id: Uuid::new_v4(), parse_id: Uuid::new_v4() },
            ];
            let allowed = |text: &str| {
                Uuid::try_parse(text).is_ok()
                    || Purpose::parse(text).is_some()
                    || Pack::parse(text).is_some()
                    || text.parse::<Timestamp>().is_ok()
                    || text.parse::<Date>().is_ok()
                    || ["full_name", "email", "phone", "country_code", "locale", "sign_in", "privacy_notice", "changed", "email", "no_address", "channel_unavailable", "phone_call", "erasure", "letter", "staff", "staff_check", "in_person", "refine", "fake", "fake-model", "success", "title", crate::career_site::generate::PURPOSE].contains(&text)
            };
            for event in events {
                let details = event.details();
                prop_assert!(details.is_object());
                for value in details.as_object().unwrap().values() {
                    match value {
                        Value::Null | Value::Bool(_) => {}
                        Value::String(text) => prop_assert!(allowed(text), "{text}"),
                        Value::Number(n) => prop_assert_eq!(n.as_u64(), Some(u64::from(version))),
                        Value::Array(items) => {
                            for item in items {
                                prop_assert!(allowed(item.as_str().unwrap()));
                            }
                        }
                        other => prop_assert!(false, "{other}"),
                    }
                }
            }
        }

        /// The AI events hold IDs, purposes, the feature's stable name, counts, a flag, and a
        /// closed reason only.
        #[test]
        fn ai_details_hold_ids_and_closed_values_only(
            purpose in prop::sample::select(Purpose::ALL.to_vec()),
            entries in 0u64..1_000_000,
            erased in 0u64..1_000_000,
            verified in any::<bool>(),
            latest in any::<bool>(),
        ) {
            let events = [
                AuditEvent::AiSkippedNoConsent { purpose, feature: "test.score" },
                AuditEvent::AiDiscardedConsentChanged {
                    purpose,
                    feature: "test.score",
                    consent_id: ConsentId::new(),
                    latest_consent_id: latest.then(ConsentId::new),
                    call: None,
                },
                AuditEvent::AiAuditChainVerified {
                    verified,
                    entries,
                    erased_entries: erased,
                    head_chain_seq: entries,
                    broken_reason: (!verified).then_some("row_hash_mismatch"),
                    first_broken_entry_id: (!verified).then(AiAuditEntryId::new),
                },
                AuditEvent::TalentPoolSearched {
                    kind: TalentSearchKind::Natural,
                    total: u32::try_from(entries).unwrap(),
                    candidate_ids: vec![CandidateId::new()],
                },
            ];
            for event in events {
                let details = event.details();
                for value in details.as_object().unwrap().values() {
                    match value {
                        Value::String(text) => prop_assert!(
                            Uuid::try_parse(text).is_ok()
                                || Purpose::parse(text).is_some()
                                || ["test.score", "row_hash_mismatch", "natural"].contains(&text.as_str()),
                            "{text}"
                        ),
                        Value::Number(n) => prop_assert!(n.as_u64().is_some()),
                        Value::Bool(_) | Value::Null => {}
                        Value::Array(ids) => {
                            for id in ids {
                                prop_assert!(Uuid::try_parse(id.as_str().unwrap()).is_ok());
                            }
                        }
                        other => prop_assert!(false, "{other}"),
                    }
                }
            }
        }

        #[test]
        fn cursors_round_trip(micros in 0i64..4_000_000_000_000_000, id in any::<u128>()) {
            let cursor = AuditCursor {
                occurred_at: Timestamp::from_microsecond(micros).unwrap(),
                id: AuditLogId::from_uuid(Uuid::from_u128(id)),
            };
            prop_assert_eq!(AuditCursor::decode(&cursor.encode()), Some(cursor));
        }
    }
}
