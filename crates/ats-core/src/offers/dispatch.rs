//! The storage types of offer dispatch and signature (offers spec §5.1, §5.3, §5.7, §7.6, §7.8;
//! ADR 0015 A7). Types only: sending, answering and sharing belong to their slices.
//!
//! Rows that hold a digest of a candidate's contact have no `Debug`.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::fast_apply::stored_names;
use crate::ids::{
    BusinessUnitId, CandidateId, JobOfferId, LinkShareGrantId, OfferEmailId, OnboardingChecklistId,
    OnboardingDocumentId, UserId,
};

stored_names! {
    /// `offer_emails.kind` (§5.3).
    EmailKind {
        ApprovalRequest = "approval_request",
        OfferSent = "offer_sent",
        OfferAcceptedReceipt = "offer_accepted_receipt",
        OfferAnswered = "offer_answered",
        OnboardingInvitation = "onboarding_invitation",
        OnboardingReuploadRequested = "onboarding_reupload_requested",
        OnboardingCompleted = "onboarding_completed",
        OnboardingDocumentAlert = "onboarding_document_alert",
    }
    /// `offer_emails.status` (§5.3).
    EmailStatus {
        Pending = "pending",
        Sending = "sending",
        Sent = "sent",
        Skipped = "skipped",
        Failed = "failed",
    }
    /// `offer_emails.skip_reason` (§5.3).
    SkipReason {
        NoEmail = "no_email",
        CandidateErased = "candidate_erased",
        LinkSuperseded = "link_superseded",
        OfferWithdrawn = "offer_withdrawn",
        RecipientInactive = "recipient_inactive",
        RecipientChanged = "recipient_changed",
        SharedRecord = "shared_record",
        RecipientNoAccess = "recipient_no_access",
    }
    /// `job_offers.link_delivery`: how the current link version reached the candidate (§5.1).
    LinkDelivery { Email = "email", NoEmail = "no_email", Phone = "phone", Shared = "shared", }
    /// `job_offers.decline_reason` (§5.1).
    DeclineReason {
        Compensation = "compensation",
        AcceptedOtherOffer = "accepted_other_offer",
        RoleOrScope = "role_or_scope",
        LocationOrRemote = "location_or_remote",
        StartDate = "start_date",
        Personal = "personal",
        Other = "other",
    }
    /// `job_offers.answer_proof`: what authorized the answer (§5.1).
    AnswerProof {
        EmailLink = "email_link",
        PhoneCode = "phone_code",
        StaffStatement = "staff_statement",
    }
    /// `job_offers.code_request_outcome`: what the last code request did (ADR 0015 A7).
    CodeRequestOutcome {
        Sent = "sent",
        Throttled = "throttled",
        Capped = "capped",
        ChannelUnavailable = "channel_unavailable",
        Ineligible = "ineligible",
    }
}

impl EmailKind {
    /// Whether the email goes to the candidate; the others go to a user.
    pub fn is_for_candidate(self) -> bool {
        !matches!(self, Self::ApprovalRequest | Self::OfferAnswered)
    }
}

/// `offer_emails.recipient`. The address is read at send time and never stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EmailRecipient {
    Candidate {},
    User { id: UserId },
}

/// One row of `offer_emails`, without the claim columns of its delivery.
#[derive(Clone, PartialEq, Eq)]
pub struct OfferEmail {
    pub id: OfferEmailId,
    pub business_unit_id: BusinessUnitId,
    pub offer_id: JobOfferId,
    pub checklist_id: Option<OnboardingChecklistId>,
    pub document_id: Option<OnboardingDocumentId>,
    pub kind: EmailKind,
    pub recipient: EmailRecipient,
    pub link_version: Option<i32>,
    pub recipient_email_sha256: Option<String>,
    pub status: EmailStatus,
    pub skip_reason: Option<SkipReason>,
    pub created_at: Timestamp,
    pub completed_at: Option<Timestamp>,
}

/// What a share grant shared: exactly one of the two (§5.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareTarget {
    Offer(JobOfferId),
    Checklist {
        id: OnboardingChecklistId,
        /// The earlier grant of the checklist whose records this grant's holder also sees.
        carries_from: Option<LinkShareGrantId>,
    },
}

/// One row of `link_share_grants`.
#[derive(Clone, PartialEq, Eq)]
pub struct LinkShareGrant {
    pub id: LinkShareGrantId,
    pub business_unit_id: BusinessUnitId,
    pub candidate_id: CandidateId,
    pub target: ShareTarget,
    pub link_version: i32,
    /// The candidate's contact binding at the share; `None` once erased.
    pub binding_sha256: Option<String>,
    pub shared_by: UserId,
    pub created_at: Timestamp,
}
