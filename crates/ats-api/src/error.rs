//! RFC 7807 Problem Details: the only error format the API returns.
//!
//! Handlers return `Result<T, ApiError>`. [`ApiError`] is the only type that becomes an HTTP
//! error response, and each variant maps to exactly one `type`, `title`, and `status`.
//! The [`problem_details`] middleware completes every error response: it adds `instance` (the
//! request path) and `trace_id` (the request ID), converts framework errors (unknown route, wrong
//! method, oversized body, panic) that are not Problem Details yet, and logs the cause of every
//! `5xx` once, at `error` level, without putting it in the response. The log line carries a
//! [`SafeCause`](crate::safe_cause::SafeCause), never the driver or client message.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{FromRequest, OptionalFromRequest, Request};
use axum::http::header::{CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, RETRY_AFTER};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde::de::DeserializeOwned;
use utoipa::ToSchema;

use ats_core::ai::LlmError;
use ats_core::db::DbError;
use ats_core::storage::{BackendFailure, StorageError};

use crate::health::Check;
use crate::request_id::RequestId;
use crate::safe_cause;
use crate::talent_pool_contract::TalentKeyKind;

/// The media type of every error response.
pub const PROBLEM_JSON: &str = "application/problem+json";

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// One key of a write that another candidate holds (ADR 0010 section 3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct KeyConflict {
    /// `email`, `phone`, `tax_id` or `linkedin_url`.
    pub key: String,
    /// The candidate that holds the key.
    #[schema(value_type = String, format = "uuid")]
    pub candidate_id: uuid::Uuid,
}

/// One invalid field in a `validation-failed` response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct FieldError {
    /// JSON Pointer (RFC 6901) to the field in the request body. `""` is the whole body.
    pub pointer: String,
    /// `en-US`, safe to show to an end user. Never echoes the submitted value.
    pub message: String,
    /// A stable code the frontend translates, such as `tax_id.invalid_checksum`. Absent when the
    /// error has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub code: Option<String>,
    /// UTF-16 code unit offset in the submitted text where the refused part starts. Absent, as
    /// are the members below, unless the error locates a part of a text. The text itself is
    /// never returned.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub start: Option<u32>,
    /// UTF-16 code unit offset just past the refused part.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub end: Option<u32>,
    /// The kind of identity key that the part reads as.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub key_kind: Option<TalentKeyKind>,
    /// The guardrail rule that the part breaks.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub rule_id: Option<String>,
}

impl FieldError {
    pub fn new(pointer: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            pointer: pointer.into(),
            message: message.into(),
            code: None,
            start: None,
            end: None,
            key_kind: None,
            rule_id: None,
        }
    }

    /// An error with a stable `code`.
    pub fn with_code(
        pointer: impl Into<String>,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            pointer: pointer.into(),
            message: message.into(),
            code: Some(code.into()),
            start: None,
            end: None,
            key_kind: None,
            rule_id: None,
        }
    }
}

impl From<ats_core::business_units::FieldIssue> for FieldError {
    fn from(issue: ats_core::business_units::FieldIssue) -> Self {
        Self::with_code(issue.pointer, issue.code, issue.message)
    }
}

/// Every error the API can return.
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("not found")]
    NotFound,
    #[error("method not allowed")]
    MethodNotAllowed,
    #[error("malformed request")]
    MalformedRequest,
    #[error("unsupported media type")]
    UnsupportedMediaType,
    #[error("range not satisfiable")]
    RangeNotSatisfiable,
    #[error("payload too large")]
    PayloadTooLarge,
    #[error("validation failed")]
    Validation(Vec<FieldError>),
    /// An analytics period that is reversed, too long, or out of range (analytics spec §4).
    #[error("invalid analytics period")]
    AnalyticsPeriodInvalid,
    /// No credential, or a session that is expired, revoked, or unknown, or both a cookie and a
    /// Bearer key (ADR 0003 §1).
    #[error("unauthenticated")]
    Unauthenticated,
    /// Sign-in failed. One body for every cause (spec §7.3).
    #[error("invalid credentials")]
    InvalidCredentials,
    #[error("SSO not available")]
    SsoNotAvailable,
    #[error("SSO provider unavailable")]
    SsoProviderUnavailable,
    /// An unsafe request without a Bearer key whose `Origin` is missing or not `PUBLIC_ORIGIN`.
    #[error("csrf rejected")]
    CsrfRejected,
    /// Signed in, but the role does not grant the permission in this organization or business
    /// unit (spec §4).
    #[error("forbidden")]
    Forbidden,
    /// MCP key creation by a user who signs in without a password (MCP spec §7.3).
    #[error("password required")]
    PasswordRequired,
    /// The user already has the most live MCP keys (MCP spec §5.1).
    #[error("too many MCP keys")]
    McpKeyLimit,
    /// A valid API key without the `mcp:invoke` scope on `/mcp` (MCP spec §6.1).
    #[error("scope required")]
    ScopeRequired,
    /// An `MCP-Protocol-Version` the server does not support (MCP spec §6.2).
    #[error("unsupported MCP protocol version")]
    McpProtocolVersion,
    /// The `Accept` header allows no response the route can send.
    #[error("not acceptable")]
    NotAcceptable,
    /// The request needs an Enterprise feature and this is the Community build (ADR 0003 §5).
    #[error("enterprise feature")]
    EnterpriseFeature,
    /// An invitation or password reset token that is unknown, expired, used, or revoked. One
    /// type for every cause (spec §4).
    #[error("invalid token")]
    InvalidToken,
    /// The request breaks an invariant. `detail` says which, in `en-US`, and never echoes a
    /// submitted value.
    #[error("conflict")]
    Conflict { detail: &'static str },
    /// A gate decision proposal that cannot be confirmed (MCP spec §7.3a). `code` is
    /// `proposal-stale`, `proposal-expired`, or `proposal-used`.
    #[error("gate proposal conflict")]
    ProposalConflict { code: &'static str },
    /// A user write named an access version that is no longer the stored one (spec §7.5). It
    /// carries nothing about the other change.
    #[error("user access changed")]
    UserAccessChanged,
    /// Another candidate of the business unit that is not anonymized holds a key of the write
    /// (ADR 0010 section 3). `conflicts` lists only the keys the caller may see.
    #[error("candidate key held")]
    CandidateKeyHeld { conflicts: Vec<KeyConflict> },
    #[error("not a panelist")]
    NotAPanelist,
    #[error("scorecard already submitted")]
    ScorecardAlreadySubmitted,
    #[error("pipeline conflict")]
    PipelineConflict { detail: &'static str },
    #[error("pipeline not ready")]
    PipelineNotReady,
    #[error("application exists")]
    ApplicationExists { application_id: uuid::Uuid },
    #[error("assessment already sent")]
    AssessmentAlreadySent { submission_id: uuid::Uuid },
    #[error("assessment finalized")]
    AssessmentFinalized,
    #[error("assessment not final")]
    AssessmentNotFinal,
    #[error("assessment not started")]
    AssessmentNotStarted,
    #[error("assessment time over")]
    AssessmentTimeOver,
    #[error("assessment notice changed")]
    AssessmentNoticeChanged(ats_core::assessments::runner::RunnerNotice),
    /// A rediscovery add whose confirmed plan is no longer what the add would do.
    #[error("add plan changed")]
    AddPlanChanged {
        plan: Box<crate::talent_pool_contract::AddPlan>,
    },
    #[error("stage conflict")]
    StageConflict {
        current_stage: uuid::Uuid,
        revision: i64,
    },
    /// A publish or a slug change lost against the state of the career site (career site spec
    /// §4). `current` is present for a stale publish expectation.
    #[error("career site conflict")]
    CareerSiteConflict {
        detail: &'static str,
        current: Option<Option<ats_core::ids::CareerSiteRevisionId>>,
    },
    /// A review of a cluster whose members changed since the reviewer read it (spec §4).
    #[error("spam cluster changed")]
    SpamClusterChanged { revision: i32 },
    #[error("spam cluster already reviewed")]
    SpamClusterReviewed,
    #[error("bulk stage conflict")]
    BulkStageConflict {
        items: Vec<crate::pipeline_contract::StalePipelineApplication>,
        offers: Option<Vec<crate::pipeline_contract::LiveOfferApplication>>,
    },
    /// A scheduling link token that does not work, whatever the reason (interview scheduling
    /// spec §7.5).
    #[error("invalid scheduling link")]
    SchedulingLinkInvalid,
    #[error("application held")]
    ApplicationHeld,
    #[error("template archived")]
    TemplateArchived,
    /// No interviewer a new scheduling link names can be booked.
    #[error("calendar not connected")]
    CalendarNotConnected {
        interviewers: Vec<crate::scheduling_contract::SchedulingInterviewerEligibility>,
    },
    /// A second link for one application and stage: `validation-failed` with the link there is.
    #[error("scheduling link exists")]
    SchedulingLinkExists {
        link_id: uuid::Uuid,
        errors: Vec<FieldError>,
    },
    #[error("scheduling change closed")]
    SchedulingChangeClosed,
    #[error("synthesis unavailable")]
    SynthesisUnavailable(&'static str),
    #[error("invalid interview link")]
    InvalidInterviewLink,
    #[error("interview already open")]
    InterviewAlreadyOpen,
    #[error("attempts exhausted")]
    AttemptsExhausted,
    #[error("attempt in progress")]
    AttemptInProgress,
    #[error("attempt time over")]
    AttemptTimeOver,
    #[error("interview turn already claimed")]
    InterviewTurnClaimed { retry_after: Duration },
    #[error("interview turn temporarily unavailable")]
    InterviewTurnUnavailable { retry_after: Duration },
    #[error("interview state conflict")]
    InterviewStateConflict {
        status: Option<ats_core::interviews::InterviewStatus>,
    },
    /// No calendar of the link's interviewers answered.
    #[error("calendar unavailable")]
    CalendarUnavailable,
    #[error("slot unavailable")]
    SlotUnavailable,
    #[error("link already booked")]
    LinkAlreadyBooked,
    /// The booking the candidate named is no longer the link's (interview scheduling spec §7.5).
    #[error("booking changed")]
    BookingChanged {
        scheduling: Box<crate::booking_page_contract::SchedulingState>,
    },
    #[error("reminder destination changed")]
    ReminderDestinationChanged {
        scheduling: Box<crate::booking_page_contract::SchedulingState>,
    },
    /// The offer's status, or its application's stage, does not allow the operation (offers
    /// spec §4).
    #[error("offer state conflict")]
    OfferStateConflict { detail: &'static str },
    #[error("offer exists")]
    OfferExists { offer_id: uuid::Uuid },
    /// A move to a `rejected` stage of an application with a live offer (offers spec §7.15).
    #[error("offer live")]
    OfferLive { offer_id: uuid::Uuid },
    #[error("offers live")]
    BulkOfferLive {
        items: Vec<crate::pipeline_contract::LiveOfferApplication>,
    },
    #[error("offer not ready")]
    OfferNotReady(Vec<FieldError>),
    #[error("not an approver")]
    NotAnApprover,
    #[error("offer self approval not allowed")]
    OfferSelfApproval,
    #[error("offer recipient changed")]
    OfferRecipientChanged,
    #[error("recipient change needs a user")]
    RecipientChangeNeedsUser,
    /// An answer to an offer past its expiry (offers spec §7.6).
    #[error("offer expired")]
    OfferExpired,
    /// A phone share that the phone cannot carry (offers spec §7.6).
    #[error("offer contact unavailable")]
    OfferContactUnavailable,
    /// A job or opening operation a live offer refuses (offers spec §7.14).
    #[error("an offer holds the opening")]
    OfferHoldsOpening,
    /// A removal of an opening that an offer names, live or not: its row stays with the offer
    /// (offers spec §5.1), so no withdrawal helps.
    #[error("an offer names the opening")]
    OfferNamesOpening,
    /// A write targets a candidate whose personal data was erased (consent and privacy spec
    /// §4).
    #[error("candidate anonymized")]
    CandidateAnonymized,
    /// An AI operation on a candidate who has not actively consented to its purpose (consent and
    /// privacy spec §3). `code` names the purpose.
    #[error("consent required")]
    ConsentRequired {
        purpose: ats_core::country_packs::Purpose,
    },
    /// No channel of the job's Country Pack can reach the candidate: the reason per kind.
    #[error("no messaging channel is available")]
    MessagingChannelUnavailable {
        channels: Vec<crate::screening_contract::ScreeningChannel>,
    },
    /// The application already has an open screening session.
    #[error("a screening session is already open")]
    ScreeningSessionActive { session_id: uuid::Uuid },
    #[error("screening is not configured")]
    ScreeningNotConfigured,
    #[error("screening audio download capacity exhausted")]
    ScreeningAudioBusy,
    /// A save of the LLM configuration replaces a state its caller has not seen.
    #[error("the LLM configuration changed since the caller read it")]
    LlmCredentialsChanged,
    /// A save of the OIDC configuration replaces a state its caller has not seen.
    #[error("the OIDC configuration changed since the caller read it")]
    SsoConfigurationChanged,
    /// A messaging webhook that does not authenticate (async screening spec §7.6).
    #[error("webhook signature invalid")]
    WebhookSignatureInvalid,
    /// A consent grant names a notice version or hash that is no longer current (consent and
    /// privacy spec §4).
    #[error("notice changed")]
    NoticeChanged,
    /// A match settings save from a form that is out of date (resume matching spec §7.5).
    #[error("match settings changed")]
    MatchSettingsChanged,
    /// The job's knockout questions changed after the applicant read the form
    /// (career-site-and-fast-apply §7.6).
    #[error("form changed")]
    FormChanged,
    /// A resume that is no PDF, DOCX, JPEG, or PNG by its magic bytes.
    #[error("unsupported file")]
    UnsupportedFile,
    /// An import file that breaks a file-level rule (migration importer spec §6.1).
    #[error("unsupported import file")]
    UnsupportedImportFile { code: &'static str },
    /// An upload while the unit has 10 import batches that are not terminal.
    #[error("import limit")]
    ImportLimit,
    /// The operation is not allowed in the batch's status, or an expected revision is stale.
    #[error("import state conflict")]
    ImportStateConflict {
        status: ats_core::imports::model::BatchStatus,
    },
    /// Another import of the business unit is committing.
    #[error("import in progress")]
    ImportInProgress { import_id: uuid::Uuid },
    /// The file content of the batch was deleted (§7.8).
    #[error("import purged")]
    ImportPurged,
    /// A resume over the size limit of one file, inside the body limit of its route.
    #[error("resume too large")]
    ResumeTooLarge,
    /// The displayed overview belongs to a different portal session.
    #[error("portal session changed")]
    PortalSessionChanged,
    /// A consent grant while the candidate's erasure is scheduled behind a legal hold (consent
    /// and privacy spec §4, §7.6).
    #[error("erasure scheduled")]
    ErasureScheduled,
    /// A staff statement names a `phone_revision` that is no longer the candidate's (ADR 0010 §7).
    #[error("phone changed")]
    PhoneChanged,
    /// No recovery code can be sent today: the lane's allowance or the number's cap is spent.
    #[error("recovery unavailable")]
    RecoveryUnavailable,
    /// A consent grant on the proof of a phone that is not enrolled for grants (ADR 0010 §5).
    #[error("phone not enrolled")]
    PhoneNotEnrolled,
    /// A consent grant on the proof of a number that another record of the organization holds.
    #[error("phone number is shared")]
    PhoneSharedNumber,
    /// A portal session opened by a phone code asks to export or erase directly.
    #[error("identity check required")]
    IdentityCheckRequired,
    /// A portal erasure from a portal session opened more than 15 minutes ago (consent and
    /// privacy spec §4, §7.6).
    #[error("recent sign-in required")]
    RecentSignInRequired,
    /// The operation is not allowed in the job's current status, such as an edit of a job that
    /// is not a draft (job requisitions spec §4). `detail` names the status.
    #[error("job state conflict")]
    JobStateConflict { status: ats_core::jobs::JobStatus },
    /// A confirmation for a job that takes no application while its status says it could: its
    /// unit is archived, which nothing public says.
    #[error("job state conflict")]
    JobNotAccepting,
    /// A confirmation that would add a sixth submission to an application.
    #[error("submission cap")]
    SubmissionCap,
    /// A workflow transition is not allowed in the job's current status, such as approving a job
    /// that is not pending, or the second of two racing approvals (spec §7.4). `detail` names
    /// the status.
    #[error("job transition conflict")]
    JobTransitionConflict { status: ats_core::jobs::JobStatus },
    /// An operation on an opening is not allowed in the opening's current status (spec §7.5).
    #[error("opening state conflict")]
    OpeningStateConflict {
        status: ats_core::jobs::OpeningStatus,
    },
    /// The approver is the user who submitted the job (spec §7.4, Q1).
    #[error("self approval not allowed")]
    SelfApprovalNotAllowed,
    /// The job is incomplete or has a `block` finding (spec §7.4). Each problem has a pointer
    /// and a code, as in a validation failure.
    #[error("job not ready")]
    JobNotReady(Vec<FieldError>),
    #[error("rate limited")]
    RateLimited { retry_after: Duration },
    #[error("too many streams")]
    TooManyStreams { retry_after: Duration },
    #[error("budget exhausted")]
    BudgetExhausted { retry_after: Duration },
    /// The organization has no usable LLM configuration for the AI Job Architect (job
    /// requisitions spec §4, §7.7): the gateway's `NotConfigured` on that route. The page
    /// links to the AI provider settings.
    #[error("ai not configured")]
    AiNotConfigured,
    /// A readiness check failed. Carries only check names and pass/fail.
    #[error("not ready")]
    NotReady { checks: Vec<Check> },
    /// A third-party secret (a BYOK provider key) must be stored and `SECRETS_ENCRYPTION_KEYS`
    /// is not set. Nothing was stored (ADR 0003 §6).
    #[error("encryption not configured")]
    EncryptionNotConfigured,
    /// The user has a calendar connected.
    #[error("calendar already connected")]
    CalendarAlreadyConnected,
    /// A webhook URL fails a rule of MCP and webhooks spec §6.6.
    #[error("webhook url rejected")]
    WebhookUrlRejected {
        rule: ats_core::webhooks::settings::UrlRule,
    },
    /// The organization has the most webhook endpoints it can have.
    #[error("webhook endpoint limit")]
    WebhookLimit,
    /// A redelivery, other than of a test event, to a disabled endpoint (MCP spec §7.5).
    #[error("webhook endpoint disabled")]
    WebhookEndpointDisabled,
    /// A guarded write did not get a lock within its `lock_timeout`, rolled back, and wrote
    /// nothing (ADR 0007 §1). `503` with a `Retry-After` of the `lock_timeout` in whole seconds,
    /// rounded up, at least one.
    #[error("lock timeout")]
    LockTimeout { retry_after: Duration },
    #[error("recording playback capacity reached")]
    PlaybackBusy { retry_after: Duration },
    /// The server has no volume for compliance export packs. A `service-unavailable` with its
    /// own detail, as a retry cannot succeed until an operator configures it.
    #[error("compliance export storage not configured")]
    ComplianceExportNotConfigured,
    /// A dependency (such as the database) is temporarily unavailable.
    #[error("service unavailable")]
    ServiceUnavailable(#[source] BoxError),
    /// Portal sign-in spent the link before a temporary failure prevented delivery of the cookie.
    #[error("portal link consumed")]
    PortalLinkConsumed(#[source] DbError),
    /// A privacy write lost its database connection while committing, so it is not known
    /// whether it took effect. Unlike [`ApiError::ServiceUnavailable`], the client must not
    /// resubmit blindly: it checks the outcome first (or retries with the same idempotency key).
    #[error("commit outcome unknown")]
    OutcomeUnknown(#[source] DbError),
    /// An external service failed.
    #[error("upstream failed")]
    UpstreamFailed(#[source] BoxError),
    /// Anything else. The cause is logged, never returned.
    #[error("internal error")]
    Internal(#[source] BoxError),
}

impl ApiError {
    /// The answer to a failed commit of a privacy write. A lost connection (`Unavailable`)
    /// leaves the outcome unknown; any other failure is a rollback the database confirmed.
    pub fn commit_failed(err: DbError) -> Self {
        match err {
            DbError::Unavailable(_) => Self::OutcomeUnknown(err),
            err => err.into(),
        }
    }

    pub fn internal(cause: impl Into<BoxError>) -> Self {
        Self::Internal(cause.into())
    }

    pub fn service_unavailable(cause: impl Into<BoxError>) -> Self {
        Self::ServiceUnavailable(cause.into())
    }

    pub fn upstream_failed(cause: impl Into<BoxError>) -> Self {
        Self::UpstreamFailed(cause.into())
    }

    /// The stable `type` URI.
    pub fn problem_type(&self) -> &'static str {
        self.kind().problem_type
    }

    pub fn status(&self) -> StatusCode {
        self.kind().status
    }

    fn kind(&self) -> &'static ProblemKind {
        match self {
            Self::NotFound => &NOT_FOUND,
            Self::MethodNotAllowed => &METHOD_NOT_ALLOWED,
            Self::MalformedRequest => &MALFORMED_REQUEST,
            Self::UnsupportedMediaType => &UNSUPPORTED_MEDIA_TYPE,
            Self::RangeNotSatisfiable => &RANGE_NOT_SATISFIABLE,
            Self::PayloadTooLarge => &PAYLOAD_TOO_LARGE,
            Self::Validation(_) | Self::SchedulingLinkExists { .. } => &VALIDATION_FAILED,
            Self::AnalyticsPeriodInvalid => &ANALYTICS_PERIOD_INVALID,
            Self::Unauthenticated => &UNAUTHENTICATED,
            Self::InvalidCredentials => &INVALID_CREDENTIALS,
            Self::SsoNotAvailable => &SSO_NOT_AVAILABLE,
            Self::SsoProviderUnavailable => &SSO_PROVIDER_UNAVAILABLE,
            Self::CsrfRejected => &CSRF_REJECTED,
            Self::Forbidden | Self::PasswordRequired => &FORBIDDEN,
            Self::McpKeyLimit | Self::ProposalConflict { .. } => &CONFLICT,
            Self::ScopeRequired => &SCOPE_REQUIRED,
            Self::McpProtocolVersion => &MCP_PROTOCOL_VERSION,
            Self::NotAcceptable => &NOT_ACCEPTABLE,
            Self::EnterpriseFeature => &ENTERPRISE_FEATURE,
            Self::InvalidToken => &INVALID_TOKEN,
            Self::Conflict { .. } => &CONFLICT,
            Self::UserAccessChanged => &USER_ACCESS_CHANGED,
            Self::CandidateKeyHeld { .. } => &CANDIDATE_KEY_HELD,
            Self::PipelineConflict { .. } => &PIPELINE_CONFLICT,
            Self::NotAPanelist => &NOT_A_PANELIST,
            Self::ScorecardAlreadySubmitted => &SCORECARD_ALREADY_SUBMITTED,
            Self::PipelineNotReady => &PIPELINE_NOT_READY,
            Self::ApplicationExists { .. } => &APPLICATION_EXISTS,
            Self::AssessmentAlreadySent { .. } => &ASSESSMENT_ALREADY_SENT,
            Self::AssessmentFinalized => &ASSESSMENT_FINALIZED,
            Self::AssessmentNotFinal => &ASSESSMENT_NOT_FINAL,
            Self::AssessmentNotStarted => &ASSESSMENT_NOT_STARTED,
            Self::AssessmentTimeOver => &ASSESSMENT_TIME_OVER,
            Self::AddPlanChanged { .. } => &ADD_PLAN_CHANGED,
            Self::StageConflict { .. } | Self::BulkStageConflict { .. } => &STAGE_CONFLICT,
            Self::CareerSiteConflict { .. } => &CAREER_SITE_CONFLICT,
            Self::SpamClusterChanged { .. } => &SPAM_CLUSTER_CHANGED,
            Self::SpamClusterReviewed => &SPAM_CLUSTER_REVIEWED,
            Self::CandidateAnonymized => &CANDIDATE_ANONYMIZED,
            Self::ConsentRequired { .. } => &CONSENT_REQUIRED,
            Self::MessagingChannelUnavailable { .. } => &MESSAGING_CHANNEL_UNAVAILABLE,
            Self::ScreeningSessionActive { .. } => &SCREENING_SESSION_ACTIVE,
            Self::ScreeningNotConfigured => &SCREENING_NOT_CONFIGURED,
            Self::ScreeningAudioBusy => &SCREENING_AUDIO_BUSY,
            Self::LlmCredentialsChanged => &LLM_CREDENTIALS_CHANGED,
            Self::SsoConfigurationChanged => &SSO_CONFIGURATION_CHANGED,
            Self::WebhookSignatureInvalid => &WEBHOOK_SIGNATURE_INVALID,
            Self::AssessmentNoticeChanged(_) | Self::NoticeChanged => &NOTICE_CHANGED,
            Self::MatchSettingsChanged => &MATCH_SETTINGS_CHANGED,
            Self::FormChanged => &FORM_CHANGED,
            Self::UnsupportedFile | Self::ResumeTooLarge | Self::UnsupportedImportFile { .. } => {
                &UNSUPPORTED_FILE
            }
            Self::ImportLimit => &IMPORT_LIMIT,
            Self::ImportStateConflict { .. } => &IMPORT_STATE_CONFLICT,
            Self::ImportInProgress { .. } => &IMPORT_IN_PROGRESS,
            Self::ImportPurged => &IMPORT_PURGED,
            Self::PortalSessionChanged => &PORTAL_SESSION_CHANGED,
            Self::ErasureScheduled => &ERASURE_SCHEDULED,
            Self::PhoneChanged => &PHONE_CHANGED,
            Self::RecoveryUnavailable => &RECOVERY_UNAVAILABLE,
            Self::PhoneNotEnrolled => &PHONE_NOT_ENROLLED,
            Self::PhoneSharedNumber => &PHONE_SHARED_NUMBER,
            Self::IdentityCheckRequired => &IDENTITY_CHECK_REQUIRED,
            Self::RecentSignInRequired => &RECENT_SIGN_IN_REQUIRED,
            Self::SubmissionCap => &SUBMISSION_CAP,
            Self::JobStateConflict { .. }
            | Self::JobNotAccepting
            | Self::JobTransitionConflict { .. }
            | Self::OpeningStateConflict { .. } => &JOB_STATE_CONFLICT,
            Self::SelfApprovalNotAllowed | Self::OfferSelfApproval => &SELF_APPROVAL_NOT_ALLOWED,
            Self::SchedulingLinkInvalid | Self::InvalidInterviewLink => &INVALID_SCHEDULING_LINK,
            Self::ApplicationHeld => &APPLICATION_HELD,
            Self::TemplateArchived => &TEMPLATE_ARCHIVED,
            Self::CalendarNotConnected { .. } => &CALENDAR_NOT_CONNECTED,
            Self::SchedulingChangeClosed => &SCHEDULING_CHANGE_CLOSED,
            Self::SynthesisUnavailable(_) => &SYNTHESIS_UNAVAILABLE,
            Self::InterviewAlreadyOpen => &INTERVIEW_ALREADY_OPEN,
            Self::AttemptsExhausted => &ATTEMPTS_EXHAUSTED,
            Self::AttemptInProgress => &ATTEMPT_IN_PROGRESS,
            Self::AttemptTimeOver => &ATTEMPT_TIME_OVER,
            Self::InterviewStateConflict { .. } | Self::InterviewTurnClaimed { .. } => {
                &INTERVIEW_STATE_CONFLICT
            }
            Self::InterviewTurnUnavailable { .. } => &SERVICE_UNAVAILABLE,
            Self::CalendarUnavailable => &CALENDAR_UNAVAILABLE,
            Self::SlotUnavailable => &SLOT_UNAVAILABLE,
            Self::LinkAlreadyBooked => &LINK_ALREADY_BOOKED,
            Self::BookingChanged { .. } => &BOOKING_CHANGED,
            Self::ReminderDestinationChanged { .. } => &REMINDER_DESTINATION_CHANGED,
            Self::OfferStateConflict { .. } => &OFFER_STATE_CONFLICT,
            Self::OfferExists { .. } => &OFFER_EXISTS,
            Self::OfferLive { .. } | Self::BulkOfferLive { .. } => &OFFER_LIVE,
            Self::OfferNotReady(_) => &OFFER_NOT_READY,
            Self::NotAnApprover => &NOT_AN_APPROVER,
            Self::OfferRecipientChanged => &OFFER_RECIPIENT_CHANGED,
            Self::RecipientChangeNeedsUser => &RECIPIENT_CHANGE_NEEDS_USER,
            Self::OfferExpired => &OFFER_EXPIRED,
            Self::OfferContactUnavailable => &OFFER_CONTACT_UNAVAILABLE,
            Self::OfferHoldsOpening | Self::OfferNamesOpening => &JOB_STATE_CONFLICT,
            Self::JobNotReady(_) => &JOB_NOT_READY,
            Self::RateLimited { .. } => &RATE_LIMITED,
            Self::TooManyStreams { .. } => &TOO_MANY_STREAMS,
            Self::BudgetExhausted { .. } => &BUDGET_EXHAUSTED,
            Self::AiNotConfigured => &AI_NOT_CONFIGURED,
            Self::NotReady { .. } => &NOT_READY,
            Self::EncryptionNotConfigured => &ENCRYPTION_NOT_CONFIGURED,
            Self::CalendarAlreadyConnected => &CALENDAR_ALREADY_CONNECTED,
            Self::WebhookUrlRejected { .. } => &WEBHOOK_URL_REJECTED,
            Self::WebhookLimit | Self::WebhookEndpointDisabled => &CONFLICT,
            Self::ServiceUnavailable(_)
            | Self::PlaybackBusy { .. }
            | Self::LockTimeout { .. }
            | Self::ComplianceExportNotConfigured => &SERVICE_UNAVAILABLE,
            Self::PortalLinkConsumed(_) => &PORTAL_LINK_CONSUMED,
            Self::OutcomeUnknown(_) => &OUTCOME_UNKNOWN,
            Self::UpstreamFailed(_) => &UPSTREAM_FAILED,
            Self::Internal(_) => &INTERNAL_ERROR,
        }
    }

    /// The `detail` member: the problem type's fixed text, or the variant's own.
    fn detail(&self) -> &'static str {
        match self {
            Self::SynthesisUnavailable(detail) => detail,
            Self::InterviewStateConflict {
                status: Some(status),
            } => {
                use ats_core::interviews::InterviewStatus::*;
                match status {
                    AwaitingSpeakers => "awaiting_speakers",
                    Ready => "ready",
                    Invited => "invited",
                    InProgress => "in_progress",
                    Completed => "completed",
                    Incomplete => "incomplete",
                    OptedOut => "opted_out",
                    Expired => "expired",
                    Cancelled => "cancelled",
                    Purged => "purged",
                }
            }
            Self::Conflict { detail }
            | Self::PipelineConflict { detail }
            | Self::OfferStateConflict { detail }
            | Self::CareerSiteConflict { detail, .. } => detail,
            Self::OfferSelfApproval => "You submitted this offer, so another user must approve it.",
            Self::OfferHoldsOpening => "An offer holds the opening. Withdraw the offer first.",
            Self::OfferNamesOpening => "An offer names the opening, so it cannot be removed.",
            Self::JobStateConflict { status } => job_state_detail(*status),
            Self::JobNotAccepting => "The job does not accept applications.",
            Self::ResumeTooLarge => "A resume file can be at most 10 MiB.",
            Self::UnsupportedImportFile { .. } => {
                "Send a CSV file, or a JSON file that is an array of objects, inside the limits."
            }
            Self::ImportStateConflict { status } => import_state_detail(*status),
            Self::JobTransitionConflict { status } => job_transition_detail(*status),
            Self::OpeningStateConflict { status } => opening_state_detail(*status),
            Self::PasswordRequired => "Creating an MCP key needs a password on this account.",
            Self::ProposalConflict { code } => match *code {
                "proposal-used" => "This proposal was already confirmed.",
                "proposal-expired" => "This proposal expired. Propose the decision again.",
                _ => {
                    "What this proposal was made for changed or ended. Propose the decision again."
                }
            },
            Self::McpKeyLimit => "You already have 5 live MCP keys. Revoke one first.",
            Self::WebhookEndpointDisabled => "The webhook endpoint is disabled.",
            Self::ComplianceExportNotConfigured => {
                "Compliance export storage is not configured on this server."
            }
            _ => self.kind().detail,
        }
    }

    /// The `code` member, for a problem type with more than one cause.
    fn code(&self) -> Option<&'static str> {
        match self {
            Self::PasswordRequired => Some("password-required"),
            Self::ConsentRequired { purpose } => Some(purpose.as_str()),
            Self::McpKeyLimit => Some("mcp_keys.limit"),
            Self::ProposalConflict { code } => Some(code),
            Self::WebhookLimit => Some("webhooks.limit"),
            Self::WebhookEndpointDisabled => Some("webhooks.endpoint_disabled"),
            Self::WebhookUrlRejected { rule } => Some(rule.as_str()),
            Self::UnsupportedImportFile { code } => Some(code),
            _ => None,
        }
    }

    /// The Problem Details object of this error, built as the response body is: a tool error of
    /// `/mcp` carries it.
    pub(crate) fn problem_value(
        &self,
        instance: &str,
        trace_id: Option<&str>,
    ) -> serde_json::Value {
        serde_json::from_slice(&problem_bytes(self, Some(instance), trace_id))
            .expect("Problem Details always serialize")
    }

    fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::RateLimited { retry_after }
            | Self::BudgetExhausted { retry_after }
            | Self::TooManyStreams { retry_after }
            | Self::PlaybackBusy { retry_after }
            | Self::InterviewTurnClaimed { retry_after }
            | Self::InterviewTurnUnavailable { retry_after }
            | Self::LockTimeout { retry_after } => Some(*retry_after),
            Self::CalendarUnavailable => Some(CALENDAR_RETRY_AFTER),
            _ => None,
        }
    }
}

/// The `detail` of `job-state-conflict`: the job's current status, never anything it holds.
fn job_state_detail(status: ats_core::jobs::JobStatus) -> &'static str {
    use ats_core::jobs::JobStatus;
    match status {
        JobStatus::Draft => "The job is draft; this operation is not allowed in that status.",
        JobStatus::PendingApproval => {
            "The job is pending_approval; only a draft job changes. Withdraw it first."
        }
        JobStatus::Open => "The job is open; only a draft job changes. Unpublish it first.",
        JobStatus::Closed => "The job is closed; only a draft job changes.",
        JobStatus::Filled => "The job is filled; only a draft job changes.",
    }
}

/// The `detail` of `import-state-conflict`: the batch's current status.
fn import_state_detail(status: ats_core::imports::model::BatchStatus) -> &'static str {
    use ats_core::imports::model::BatchStatus as Status;
    match status {
        Status::Inspecting => "The import is inspecting. Wait until the file is read.",
        Status::NeedsMapping => "The import is needs_mapping; it has no preview yet.",
        Status::Validating => "The import is validating. Wait until the preview is ready.",
        Status::Previewed => "The import is previewed; read it again, it changed.",
        Status::Committing => "The import is committing.",
        Status::Completed => "The import is completed.",
        Status::Cancelled => "The import is cancelled.",
        Status::Failed => "The import is failed.",
        Status::Expired => "The import is expired.",
    }
}

/// The `detail` of `job-state-conflict` for a workflow transition: the job's current status.
fn job_transition_detail(status: ats_core::jobs::JobStatus) -> &'static str {
    use ats_core::jobs::JobStatus;
    match status {
        JobStatus::Draft => "The job is draft; this operation is not allowed in that status.",
        JobStatus::PendingApproval => {
            "The job is pending_approval; this operation is not allowed in that status, or the approval is not the pending one."
        }
        JobStatus::Open => "The job is open; this operation is not allowed in that status.",
        JobStatus::Closed => "The job is closed; this operation is not allowed in that status.",
        JobStatus::Filled => "The job is filled; this operation is not allowed in that status.",
    }
}

/// The `detail` of `job-state-conflict` for an opening: the opening's current status.
fn opening_state_detail(status: ats_core::jobs::OpeningStatus) -> &'static str {
    use ats_core::jobs::OpeningStatus;
    match status {
        OpeningStatus::Open => "The opening is open; this operation is not allowed in that status.",
        OpeningStatus::Filled => {
            "The opening is filled; this operation is not allowed in that status."
        }
        OpeningStatus::Cancelled => {
            "The opening is cancelled; this operation is not allowed in that status."
        }
    }
}

impl From<ats_core::auth::permissions::AuthError> for ApiError {
    fn from(err: ats_core::auth::permissions::AuthError) -> Self {
        use ats_core::auth::permissions::AuthError;
        match err {
            AuthError::Unauthenticated => Self::Unauthenticated,
            AuthError::Forbidden => Self::Forbidden,
            AuthError::NotFound => Self::NotFound,
        }
    }
}

impl ApiError {
    /// The answer to a lock wait that passed `lock_timeout` (ADR 0007 §1): `503` with a
    /// `Retry-After` of `lock_timeout` rounded up to whole seconds, at least one. Never `500`.
    pub fn lock_timeout(lock_timeout: Duration) -> Self {
        let secs = lock_timeout.as_secs() + u64::from(lock_timeout.subsec_nanos() > 0);
        Self::LockTimeout {
            retry_after: Duration::from_secs(secs.max(1)),
        }
    }
}

impl From<DbError> for ApiError {
    fn from(err: DbError) -> Self {
        match err {
            DbError::Unavailable(_) | DbError::BudgetExceeded => Self::service_unavailable(err),
            // A guarded write maps its own timeout with its configured `lock_timeout`; this is
            // the default for any other path.
            DbError::LockTimeout => {
                Self::lock_timeout(ats_core::config::DatabaseSettings::DEFAULT_LOCK_TIMEOUT)
            }
            other => Self::internal(other),
        }
    }
}

/// How long a client waits after a provider rate limit that named no `Retry-After`: one rate
/// window.
pub const DEFAULT_PROVIDER_RETRY_AFTER: Duration = Duration::from_secs(60);

/// LLM gateway errors (spec §5.3): the rate limit and the budget are `429` with `Retry-After`,
/// an oversized prompt is `413`, provider failures are `502 upstream-failed`, a usage store
/// outage is `503`, and a missing configuration or capability is `500`.
impl From<LlmError> for ApiError {
    fn from(err: LlmError) -> Self {
        match err {
            LlmError::RateLimited { retry_after } => Self::RateLimited { retry_after },
            LlmError::ProviderRateLimited { retry_after } => Self::RateLimited {
                retry_after: retry_after.unwrap_or(DEFAULT_PROVIDER_RETRY_AFTER),
            },
            LlmError::BudgetExhausted { retry_after, .. } => Self::BudgetExhausted { retry_after },
            LlmError::InputTooLarge { .. } => Self::PayloadTooLarge,
            LlmError::AuthenticationFailed
            | LlmError::ProviderUnavailable
            | LlmError::Timeout
            | LlmError::ProviderRejected { .. }
            | LlmError::SchemaViolation => Self::upstream_failed(err),
            LlmError::Storage(DbError::Unavailable(_)) => Self::service_unavailable(err),
            LlmError::NotConfigured | LlmError::Unsupported { .. } | LlmError::Storage(_) => {
                Self::internal(err)
            }
        }
    }
}

/// Object storage errors (spec §5.3): a missing object is `404`, unsupported or mismatched (or
/// empty) content is `415`, a file over the limit is `413`, a failing S3 backend is `502`, and a
/// local filesystem failure or a caller bug (an existing key, an out-of-range lifetime) is
/// `500`.
impl From<StorageError> for ApiError {
    fn from(err: StorageError) -> Self {
        match err {
            StorageError::NotFound => Self::NotFound,
            StorageError::UnsupportedContent
            | StorageError::ContentMismatch { .. }
            | StorageError::Empty => Self::UnsupportedMediaType,
            StorageError::TooLarge { .. } => Self::PayloadTooLarge,
            StorageError::Backend(
                BackendFailure::Unreachable
                | BackendFailure::Status(_)
                | BackendFailure::InvalidResponse,
            ) => Self::upstream_failed(err),
            StorageError::Backend(BackendFailure::Io(_) | BackendFailure::Configuration)
            | StorageError::AlreadyExists
            | StorageError::InvalidTtl => Self::internal(err),
        }
    }
}

/// The fixed members of one problem type.
struct ProblemKind {
    problem_type: &'static str,
    title: &'static str,
    status: StatusCode,
    detail: &'static str,
}

/// The `Retry-After` of `calendar-unavailable` (interview scheduling spec §4).
const CALENDAR_RETRY_AFTER: Duration = Duration::from_secs(30);

const GENERIC_5XX_DETAIL: &str = "The server could not complete the request. Try again later.";

macro_rules! kinds {
    ($($name:ident: $slug:literal, $status:ident, $title:literal, $detail:expr;)*) => {
        $(const $name: ProblemKind = ProblemKind {
            problem_type: concat!("urn:talvoro:problem:", $slug),
            title: $title,
            status: StatusCode::$status,
            detail: $detail,
        };)*
    };
}

kinds! {
    NOT_FOUND: "not-found", NOT_FOUND, "Not Found", "The requested resource does not exist.";
    METHOD_NOT_ALLOWED: "method-not-allowed", METHOD_NOT_ALLOWED, "Method Not Allowed",
        "The resource does not support this HTTP method.";
    MALFORMED_REQUEST: "malformed-request", BAD_REQUEST, "Malformed Request",
        "The request body is not well-formed JSON.";
    RANGE_NOT_SATISFIABLE: "range-not-satisfiable", RANGE_NOT_SATISFIABLE, "Range Not Satisfiable", "Request one satisfiable byte range.";
    UNSUPPORTED_MEDIA_TYPE: "unsupported-media-type", UNSUPPORTED_MEDIA_TYPE, "Unsupported Media Type",
        "The request content type is not supported.";
    PAYLOAD_TOO_LARGE: "payload-too-large", PAYLOAD_TOO_LARGE, "Payload Too Large",
        "The request body is larger than the allowed limit.";
    ANALYTICS_PERIOD_INVALID: "analytics-period-invalid", UNPROCESSABLE_ENTITY,
        "Invalid Analytics Period",
        "Choose a period of at most 366 days that starts no earlier than 2000-01-01 and ends no later than tomorrow (UTC).";
    VALIDATION_FAILED: "validation-failed", UNPROCESSABLE_ENTITY, "Validation Failed",
        "One or more fields are invalid. See errors for details.";
    UNAUTHENTICATED: "unauthenticated", UNAUTHORIZED, "Unauthenticated",
        "Sign in to continue. The session is missing, expired, or no longer valid.";
    INVALID_CREDENTIALS: "invalid-credentials", UNAUTHORIZED, "Invalid Credentials",
        "The organization, email, or password is incorrect.";
    SSO_NOT_AVAILABLE: "sso-not-available", BAD_REQUEST, "SSO Not Available",
        "Single sign-on is unavailable for this organization and email domain.";
    SSO_PROVIDER_UNAVAILABLE: "sso-provider-unavailable", BAD_GATEWAY, "SSO Provider Unavailable",
        "The organization's identity provider is unavailable. Try again later.";
    SCOPE_REQUIRED: "scope-required", FORBIDDEN, "Scope Required",
        "This API key does not have the mcp:invoke scope. Use an MCP key.";
    MCP_PROTOCOL_VERSION: "mcp-protocol-version", BAD_REQUEST, "Unsupported MCP Protocol Version",
        "Use protocol version 2025-06-18 or 2025-11-25.";
    NOT_ACCEPTABLE: "not-acceptable", NOT_ACCEPTABLE, "Not Acceptable",
        "This resource answers with application/json only.";
    CSRF_REJECTED: "csrf-rejected", FORBIDDEN, "CSRF Rejected",
        "The request did not come from this application's origin.";
    FORBIDDEN: "forbidden", FORBIDDEN, "Forbidden",
        "Your role does not allow this in this organization or business unit.";
    ENTERPRISE_FEATURE: "enterprise-feature", FORBIDDEN, "Enterprise Feature",
        "This feature is available in the Enterprise Edition only.";
    INVALID_TOKEN: "invalid-token", BAD_REQUEST, "Invalid Token",
        "The link is not valid. It may have expired, been used, or been replaced by a newer one.";
    INVALID_SCHEDULING_LINK: "invalid-token", UNAUTHORIZED, "Invalid Token",
        "The link is not valid. It may have expired, been used, or been replaced by a newer one.";
    APPLICATION_HELD: "application-held", CONFLICT, "Application Held",
        "The application is not confirmed yet, so nothing is sent to it.";
    TEMPLATE_ARCHIVED: "template-archived", CONFLICT, "Template Archived",
        "The template is archived, so it cannot be edited or sent.";
    CALENDAR_NOT_CONNECTED: "calendar-not-connected", CONFLICT, "Calendar Not Connected",
        "No interviewer of this link can be booked. Each one needs a connected calendar and working hours.";
    SCHEDULING_CHANGE_CLOSED: "scheduling-change-closed", CONFLICT, "Scheduling Change Closed",
        "The link or its interview can no longer change.";
    SYNTHESIS_UNAVAILABLE: "synthesis-unavailable", CONFLICT, "Synthesis Unavailable",
        "The interview needs a scorecard template and a candidate segment.";
    INTERVIEW_ALREADY_OPEN: "interview-already-open", CONFLICT, "Interview Already Open",
        "An interview is already open for this application and stage.";
    ATTEMPTS_EXHAUSTED: "attempts-exhausted", CONFLICT, "Attempts Exhausted",
        "There are no attempts left for this mode.";
    ATTEMPT_IN_PROGRESS: "attempt-in-progress", CONFLICT, "Attempt In Progress",
        "Finish the current attempt before starting another.";
    ATTEMPT_TIME_OVER: "attempt-time-over", CONFLICT, "Attempt Time Over",
        "The answer arrived after the deadline.";
    INTERVIEW_STATE_CONFLICT: "interview-state-conflict", CONFLICT, "Interview State Conflict",
        "This operation is unavailable in the current interview state.";
    CALENDAR_UNAVAILABLE: "calendar-unavailable", SERVICE_UNAVAILABLE, "Calendar Unavailable",
        "The interviewers' calendars did not answer. Try again in a moment.";
    SLOT_UNAVAILABLE: "slot-unavailable", CONFLICT, "Slot Unavailable",
        "This time is no longer free. Choose another one.";
    LINK_ALREADY_BOOKED: "link-already-booked", CONFLICT, "Link Already Booked",
        "This link already has a booking.";
    BOOKING_CHANGED: "booking-changed", CONFLICT, "Booking Changed",
        "The booking is not what you last saw.";
    REMINDER_DESTINATION_CHANGED: "reminder-destination-changed", CONFLICT, "Reminder Destination Changed",
        "Your contact details changed. Choose a reminder again.";
    CONFLICT: "conflict", CONFLICT, "Conflict",
        "The request conflicts with the current state of the resource.";
    USER_ACCESS_CHANGED: "user-access-changed", CONFLICT, "User Access Changed",
        "This user's access is not what you last read. Read the user again before you save.";
    CANDIDATE_KEY_HELD: "candidate-key-held", CONFLICT, "Candidate Key Held",
        "Another candidate of this business unit who is not anonymized holds one of the keys of this request.";
    NOT_A_PANELIST: "not-a-panelist", FORBIDDEN, "Not a Panelist",
        "You are not on the panel for this application stage.";
    SCORECARD_ALREADY_SUBMITTED: "scorecard-already-submitted", CONFLICT, "Scorecard Already Submitted",
        "A submitted scorecard is final.";
    PIPELINE_CONFLICT: "pipeline-conflict", CONFLICT, "Pipeline Conflict",
        "The request conflicts with the current state of the pipeline.";
    PIPELINE_NOT_READY: "pipeline-not-ready", CONFLICT, "Pipeline Not Ready",
        "This job has no active stage.";
    ASSESSMENT_ALREADY_SENT: "assessment-already-sent", CONFLICT, "Assessment Already Sent",
        "This template already has a submission for this application.";
    ASSESSMENT_FINALIZED: "assessment-finalized", CONFLICT, "Assessment Finalized",
        "This submission is final.";
    ASSESSMENT_NOT_FINAL: "assessment-not-final", CONFLICT, "Assessment Not Final",
        "Cancel the open submission instead.";
    ASSESSMENT_NOT_STARTED: "assessment-not-started", CONFLICT, "Assessment Not Started",
        "Start the assessment before answering.";
    ASSESSMENT_TIME_OVER: "assessment-time-over", CONFLICT, "Assessment Time Over",
        "The deadline and network tolerance have passed.";
    APPLICATION_EXISTS: "application-exists", CONFLICT, "Application Exists",
        "This candidate already has an application for this job.";
    ADD_PLAN_CHANGED: "add-plan-changed", CONFLICT, "Add Plan Changed",
        "What adding this person would do has changed. Check the plan and confirm again.";
    STAGE_CONFLICT: "stage-conflict", CONFLICT, "Stage Conflict",
        "One or more applications changed stages. Refresh before moving them.";
    SPAM_CLUSTER_CHANGED: "spam-cluster-changed", CONFLICT, "Spam Cluster Changed",
        "Members joined or left this group since you read it. Load it again and decide.";
    SPAM_CLUSTER_REVIEWED: "spam-cluster-reviewed", CONFLICT, "Spam Cluster Reviewed",
        "This group was already reviewed.";
    CAREER_SITE_CONFLICT: "career-site-conflict", CONFLICT, "Career Site Conflict",
        "The request conflicts with the current state of the career site.";
    CONSENT_REQUIRED: "consent-required", CONFLICT, "Consent Required",
        "The candidate has not consented to this use of their data.";
    IMPORT_LIMIT: "import-limit", CONFLICT, "Import Limit",
        "This business unit already has 10 unfinished imports. Finish or cancel one of them.";
    IMPORT_STATE_CONFLICT: "import-state-conflict", CONFLICT, "Import State Conflict",
        "The import is in a status that does not allow this.";
    IMPORT_IN_PROGRESS: "import-in-progress", CONFLICT, "Import In Progress",
        "Another import of this business unit is running. Wait for it to end or stop it.";
    IMPORT_PURGED: "import-purged", GONE, "Import Purged",
        "The file content of this import was deleted.";
    CANDIDATE_ANONYMIZED: "candidate-anonymized", GONE, "Candidate Anonymized",
        "This candidate's personal data was erased; the record can no longer change.";
    MESSAGING_CHANNEL_UNAVAILABLE: "messaging-channel-unavailable", CONFLICT, "Messaging Channel Unavailable",
        "No messaging channel can reach this candidate now. See channels for the reason of each.";
    SCREENING_SESSION_ACTIVE: "screening-session-active", CONFLICT, "Screening Session Active",
        "This application already has an open screening session.";
    SCREENING_AUDIO_BUSY: "screening-audio-busy", SERVICE_UNAVAILABLE, "Screening Audio Busy",
        "Download capacity is in use. Retry the download.";
    SCREENING_NOT_CONFIGURED: "screening-not-configured", CONFLICT, "Screening Not Configured",
        "This job has no screening questions, or the messaging account has no opening template.";
    LLM_CREDENTIALS_CHANGED: "llm-credentials-changed", CONFLICT, "LLM Credentials Changed",
        "The configuration changed since you read it. Load it again and save.";
    SSO_CONFIGURATION_CHANGED: "sso-configuration-changed", CONFLICT, "SSO Configuration Changed",
        "The configuration changed since you read it. Load it again and save.";
    WEBHOOK_SIGNATURE_INVALID: "webhook-signature-invalid", UNAUTHORIZED, "Webhook Signature Invalid",
        "The webhook is not authenticated.";
    FORM_CHANGED: "form-changed", CONFLICT, "Form Changed",
        "The application form changed. Load it again and answer it.";
    UNSUPPORTED_FILE: "unsupported-file", UNPROCESSABLE_ENTITY, "Unsupported File",
        "Send the resume as a PDF, DOCX, JPEG, or PNG file.";
    MATCH_SETTINGS_CHANGED: "match-settings-changed", CONFLICT, "Match Settings Changed",
        "The match settings changed since you read them. Read them again before saving.";
    NOTICE_CHANGED: "notice-changed", CONFLICT, "Notice Changed",
        "The notice changed since it was shown. Read the current notice and decide again.";
    PORTAL_SESSION_CHANGED: "portal-session-changed", CONFLICT, "Portal Session Changed",
        "The portal session changed. Reload the overview and decide again.";
    ERASURE_SCHEDULED: "erasure-scheduled", CONFLICT, "Erasure Scheduled",
        "You asked us to erase your data. Until the erasure runs, you cannot give consent.";
    PHONE_CHANGED: "candidate.phone_changed", CONFLICT, "Phone Changed",
        "The candidate's phone changed since you saw it. Reload the candidate and check the person again.";
    RECOVERY_UNAVAILABLE: "recovery-unavailable", CONFLICT, "Recovery Unavailable",
        "No recovery code can be sent to this candidate today. Try again tomorrow or record a request instead.";
    PHONE_NOT_ENROLLED: "consent.phone_not_enrolled", FORBIDDEN, "Phone Not Enrolled",
        "Sign in with the link sent to your email to give consent, or ask the organization to check your identity.";
    PHONE_SHARED_NUMBER: "consent.phone_shared_number", FORBIDDEN, "Phone Number Shared",
        "Another record holds this phone number, so consent cannot be given from a phone code.";
    IDENTITY_CHECK_REQUIRED: "identity-check-required", FORBIDDEN, "Identity Check Required",
        "A phone sign-in cannot export or erase data directly. File a request instead.";
    RECENT_SIGN_IN_REQUIRED: "recent-sign-in-required", FORBIDDEN, "Recent Sign-In Required",
        "Erasing your data needs a sign-in from the last 15 minutes. Request a new link and try again.";
    JOB_STATE_CONFLICT: "job-state-conflict", CONFLICT, "Job State Conflict",
        "The operation is not allowed in the job's current status.";
    SUBMISSION_CAP: "submission-cap", CONFLICT, "Submission Cap",
        "This application already has the most submissions it can hold. What you sent was deleted.";
    SELF_APPROVAL_NOT_ALLOWED: "self-approval-not-allowed", FORBIDDEN, "Self Approval Not Allowed",
        "You submitted this job, so another user must approve it.";
    OFFER_STATE_CONFLICT: "offer-state-conflict", CONFLICT, "Offer State Conflict",
        "The operation is not allowed in the offer's current status.";
    OFFER_EXISTS: "offer-exists", CONFLICT, "Offer Exists",
        "This application already has a live offer.";
    OFFER_LIVE: "offer-live", CONFLICT, "Offer Live",
        "A live offer holds the application. Withdraw the offer before you reject the application.";
    OFFER_NOT_READY: "offer-not-ready", UNPROCESSABLE_ENTITY, "Offer Not Ready",
        "The offer is incomplete or invalid. See errors for details.";
    NOT_AN_APPROVER: "not-an-approver", FORBIDDEN, "Not an Approver",
        "You are not a pending approver of this offer revision.";
    OFFER_RECIPIENT_CHANGED: "offer-recipient-changed", CONFLICT, "Offer Recipient Changed",
        "The candidate's contact changed since the offer was submitted. Recall it and submit it again.";
    RECIPIENT_CHANGE_NEEDS_USER: "recipient-change-needs-user", FORBIDDEN, "Recipient Change Needs a User",
        "The candidate's contact changed since approval, so a user must send the offer.";
    OFFER_EXPIRED: "offer-expired", CONFLICT, "Offer Expired",
        "This offer has expired.";
    OFFER_CONTACT_UNAVAILABLE: "offer-contact-unavailable", CONFLICT, "Offer Contact Unavailable",
        "This phone cannot receive a code. Share the link instead.";
    JOB_NOT_READY: "job-not-ready", UNPROCESSABLE_ENTITY, "Job Not Ready",
        "The job is incomplete or breaks a legal guardrail rule. See errors for details.";
    RATE_LIMITED: "rate-limited", TOO_MANY_REQUESTS, "Rate Limited",
        "Too many requests. Retry after the time given in the Retry-After header.";
    TOO_MANY_STREAMS: "too-many-streams", TOO_MANY_REQUESTS, "Too Many Streams",
        "This session, organization or server has too many live board streams open. Retry after the time given in the Retry-After header.";
    BUDGET_EXHAUSTED: "budget-exhausted", TOO_MANY_REQUESTS, "Budget Exhausted",
        "The usage budget for this period is exhausted. Retry after the time given in the Retry-After header.";
    AI_NOT_CONFIGURED: "ai-not-configured", CONFLICT, "AI Not Configured",
        "This organization has no AI provider configured. An administrator can add one in the AI provider settings.";
    NOT_READY: "not-ready", SERVICE_UNAVAILABLE, "Not Ready", GENERIC_5XX_DETAIL;
    ENCRYPTION_NOT_CONFIGURED: "encryption-not-configured", SERVICE_UNAVAILABLE, "Encryption Not Configured",
        "The server cannot store secrets until an operator configures secret encryption. Nothing was stored.";
    CALENDAR_ALREADY_CONNECTED: "calendar-already-connected", CONFLICT, "Calendar Already Connected",
        "A calendar is already connected. Disconnect it first.";
    WEBHOOK_URL_REJECTED: "webhook-url-rejected", UNPROCESSABLE_ENTITY, "Webhook URL Rejected",
        "The webhook URL is not allowed. The code names the rule.";
    SERVICE_UNAVAILABLE: "service-unavailable", SERVICE_UNAVAILABLE, "Service Unavailable", GENERIC_5XX_DETAIL;
    PORTAL_LINK_CONSUMED: "portal-link-consumed", SERVICE_UNAVAILABLE, "Portal Link Consumed",
        "The link was used, but sign-in could not finish. Request a new link.";
    OUTCOME_UNKNOWN: "outcome-unknown", SERVICE_UNAVAILABLE, "Outcome Unknown",
        "The connection was lost while saving, so the change may or may not have been made. Check before you try again.";
    UPSTREAM_FAILED: "upstream-failed", BAD_GATEWAY, "Upstream Failed", GENERIC_5XX_DETAIL;
    INTERNAL_ERROR: "internal-error", INTERNAL_SERVER_ERROR, "Internal Error", GENERIC_5XX_DETAIL;
}

/// An RFC 7807 Problem Details body: the body of every error response
/// (`application/problem+json`).
// The OpenAPI `ProblemDetails` schema is generated from this type.
#[derive(Serialize, ToSchema)]
pub struct ProblemDetails<'a> {
    /// A stable URI that identifies the problem type, such as `urn:talvoro:problem:not-found`.
    #[serde(rename = "type")]
    problem_type: &'a str,
    /// A short, fixed summary of the problem type.
    title: &'a str,
    /// The HTTP status code.
    status: u16,
    /// An `en-US` explanation that is safe to show to an end user.
    detail: &'a str,
    /// The cause, on a problem type that has more than one, such as `password-required`; on
    /// `webhook-url-rejected`, the URL rule.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    code: Option<&'a str>,
    /// The request path.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    instance: Option<&'a str>,
    /// The request ID, also sent in the `x-request-id` response header.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    trace_id: Option<&'a str>,
    /// The invalid fields. Only on `validation-failed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    errors: Option<&'a [FieldError]>,
    /// The keys of the request that another candidate holds, each with that candidate, for the
    /// keys the caller may see; empty when it may see none. Only on `candidate-key-held`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    conflicts: Option<&'a [KeyConflict]>,
    /// The readiness check results. Only on `not-ready`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    checks: Option<&'a [Check]>,
    /// The batch of the unit that is committing. Only on `import-in-progress`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
    import_id: Option<uuid::Uuid>,
}

/// A response that is a page for people: [`problem_details`] leaves it as it is, whatever its
/// status.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PageResponse;

/// The `instance` a response asks the [`problem_details`] middleware to use instead of the
/// request path, so one answer is byte-identical whatever was asked (the public job `404`).
#[derive(Debug, Clone, Copy)]
pub struct FixedInstance(pub &'static str);

/// Carries the error from [`ApiError::into_response`] to the [`problem_details`] middleware.
#[derive(Clone)]
struct PendingProblem(Arc<ApiError>);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        // Without the middleware (for example in a unit test) this is already a valid body;
        // the middleware re-renders it with `instance` and `trace_id`.
        let mut response = render(&self, None, None, HeaderMap::new());
        response
            .extensions_mut()
            .insert(PendingProblem(Arc::new(self)));
        response
    }
}

fn problem_bytes(error: &ApiError, instance: Option<&str>, trace_id: Option<&str>) -> Vec<u8> {
    let kind = error.kind();
    let body = ProblemDetails {
        problem_type: kind.problem_type,
        title: kind.title,
        status: kind.status.as_u16(),
        detail: error.detail(),
        code: error.code(),
        instance,
        trace_id,
        errors: match error {
            ApiError::Validation(errors)
            | ApiError::JobNotReady(errors)
            | ApiError::OfferNotReady(errors)
            | ApiError::SchedulingLinkExists { errors, .. } => Some(errors),
            _ => None,
        },
        conflicts: match error {
            ApiError::CandidateKeyHeld { conflicts } => Some(conflicts),
            _ => None,
        },
        checks: match error {
            ApiError::NotReady { checks } => Some(checks),
            _ => None,
        },
        import_id: match error {
            ApiError::ImportInProgress { import_id } => Some(*import_id),
            _ => None,
        },
    };
    match error {
        ApiError::ApplicationExists { application_id } => {
            serde_json::to_vec(&crate::pipeline_contract::PipelineIntakeConflict {
                problem: body,
                application_id: Some(*application_id),
            })
        }
        ApiError::AssessmentNoticeChanged(notice) => {
            serde_json::to_vec(&crate::assessment_contract::StartConflict {
                problem: body,
                notice: Some(notice.clone()),
            })
        }
        ApiError::AssessmentAlreadySent { submission_id } => {
            serde_json::to_vec(&crate::assessment_contract::SendConflict {
                problem: body,
                submission_id: Some(*submission_id),
            })
        }
        ApiError::AddPlanChanged { plan } => {
            serde_json::to_vec(&crate::talent_pool_contract::RediscoveryAddConflict {
                problem: body,
                application_id: None,
                add_plan: Some((**plan).clone()),
            })
        }
        ApiError::OfferExists { offer_id } => {
            serde_json::to_vec(&crate::pipeline_contract::OfferProblem {
                problem: body,
                offer_id: Some(*offer_id),
            })
        }
        ApiError::OfferLive { offer_id } => {
            serde_json::to_vec(&crate::pipeline_contract::PipelineMoveConflict {
                problem: body,
                current_stage_id: None,
                revision: None,
                offer_id: Some(*offer_id),
            })
        }
        ApiError::BulkOfferLive { items } => {
            serde_json::to_vec(&crate::pipeline_contract::BulkPipelineMoveConflict {
                problem: body,
                items: None,
                offers: Some(items.clone()),
            })
        }
        ApiError::SpamClusterChanged { revision } => {
            serde_json::to_vec(&crate::spam_contract::SpamClusterReviewConflict {
                problem: body,
                revision: Some(*revision),
                items: None,
                offers: None,
            })
        }
        ApiError::StageConflict {
            current_stage,
            revision,
        } => serde_json::to_vec(&crate::pipeline_contract::PipelineMoveConflict {
            problem: body,
            current_stage_id: Some(*current_stage),
            revision: Some(*revision),
            offer_id: None,
        }),
        ApiError::BulkStageConflict { items, offers } => {
            serde_json::to_vec(&crate::pipeline_contract::BulkPipelineMoveConflict {
                problem: body,
                items: Some(items.clone()),
                offers: offers.clone(),
            })
        }
        ApiError::CareerSiteConflict { current, .. } => {
            serde_json::to_vec(&crate::career_site_contract::CareerSitePublishConflict {
                problem: body,
                current_published_revision_id: *current,
            })
        }
        ApiError::MessagingChannelUnavailable { channels } => {
            serde_json::to_vec(&crate::screening_contract::ScreeningStartConflict {
                problem: body,
                channels: Some(channels.clone()),
                session_id: None,
            })
        }
        ApiError::ScreeningSessionActive { session_id } => {
            serde_json::to_vec(&crate::screening_contract::ScreeningStartConflict {
                problem: body,
                channels: None,
                session_id: Some(*session_id),
            })
        }
        ApiError::CalendarNotConnected { interviewers } => {
            serde_json::to_vec(&crate::scheduling_contract::SchedulingLinkCreateConflict {
                problem: body,
                interviewers: Some(interviewers),
            })
        }
        ApiError::BookingChanged { scheduling }
        | ApiError::ReminderDestinationChanged { scheduling } => {
            serde_json::to_vec(&crate::booking_page_contract::SchedulingConflict {
                problem: body,
                scheduling: Some((**scheduling).clone()),
            })
        }
        ApiError::SchedulingLinkExists { link_id, .. } => {
            serde_json::to_vec(&crate::scheduling_contract::SchedulingLinkCreateRefusal {
                problem: body,
                existing_link_id: Some(*link_id),
            })
        }
        _ => serde_json::to_vec(&body),
    }
    .expect("Problem Details always serialize")
}

fn render(
    error: &ApiError,
    instance: Option<&str>,
    trace_id: Option<&str>,
    mut headers: HeaderMap,
) -> Response {
    let kind = error.kind();
    let bytes = problem_bytes(error, instance, trace_id);
    headers.remove(CONTENT_LENGTH);
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(PROBLEM_JSON));
    if matches!(error, ApiError::PortalSessionChanged) {
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    }
    if let Some(retry_after) = error.retry_after() {
        // Round up so a client never retries before the wait expires.
        let secs = retry_after.as_secs() + u64::from(retry_after.subsec_nanos() > 0);
        headers.insert(RETRY_AFTER, HeaderValue::from(secs));
    }
    let mut response = (kind.status, bytes).into_response();
    *response.headers_mut() = headers;
    response
}

/// Middleware that turns every error response into complete Problem Details.
pub async fn problem_details(request: Request, next: Next) -> Response {
    let mut instance = request.uri().path().to_owned();
    let trace_id = request
        .extensions()
        .get::<RequestId>()
        .map(|id| id.as_str().to_owned());
    let mut response = next.run(request).await;
    if instance.starts_with("/v1/assessments/")
        || (response.status() == StatusCode::SERVICE_UNAVAILABLE
            && (instance.contains("/assessment-submissions/")
                || instance.ends_with("/assessments")))
    {
        response = crate::routes::assessment_runner::no_store(response);
    }
    if response.extensions_mut().remove::<PageResponse>().is_some() {
        return response;
    }
    if let Some(FixedInstance(fixed)) = response.extensions_mut().remove::<FixedInstance>() {
        fixed.clone_into(&mut instance);
    }

    let error = match response.extensions_mut().remove::<PendingProblem>() {
        Some(PendingProblem(error)) => error,
        None => {
            let status = response.status();
            if !(status.is_client_error() || status.is_server_error())
                || is_problem_json(response.headers())
            {
                return response;
            }
            Arc::new(from_bare_status(status))
        }
    };

    if error.status().is_server_error() {
        let cause = safe_cause::of(error.as_ref());
        tracing::error!(
            trace_id = trace_id.as_deref().unwrap_or("-"),
            status = error.status().as_u16(),
            problem_type = error.problem_type(),
            cause = %cause.summary,
            db_error = cause.db_error,
            db_error_kind = cause.db_error_kind,
            sqlstate = cause.sqlstate.as_deref(),
            constraint = cause.constraint.as_deref(),
            table = cause.table.as_deref(),
            io_kind = cause.io_kind.as_deref(),
            "request failed"
        );
    }
    let headers = std::mem::take(response.headers_mut());
    render(&error, Some(&instance), trace_id.as_deref(), headers)
}

/// Maps an error status produced outside our handlers (routing, extractors, layers).
fn from_bare_status(status: StatusCode) -> ApiError {
    match status {
        StatusCode::NOT_FOUND => ApiError::NotFound,
        StatusCode::METHOD_NOT_ALLOWED => ApiError::MethodNotAllowed,
        StatusCode::PAYLOAD_TOO_LARGE => ApiError::PayloadTooLarge,
        StatusCode::UNSUPPORTED_MEDIA_TYPE => ApiError::UnsupportedMediaType,
        StatusCode::UNPROCESSABLE_ENTITY => ApiError::Validation(Vec::new()),
        StatusCode::SERVICE_UNAVAILABLE => ApiError::service_unavailable(BareStatus(status)),
        StatusCode::BAD_GATEWAY => ApiError::upstream_failed(BareStatus(status)),
        s if s.is_client_error() => ApiError::MalformedRequest,
        _ => ApiError::internal(BareStatus(status)),
    }
}

#[derive(Debug)]
pub(crate) struct BareStatus(StatusCode);

impl fmt::Display for BareStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a layer returned {} without a body", self.0)
    }
}

impl std::error::Error for BareStatus {}

fn is_problem_json(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with(PROBLEM_JSON))
}

/// The cause of the `500` for a handler panic. It carries no part of the panic payload.
#[derive(Debug, thiserror::Error)]
#[error("a request handler panicked")]
pub(crate) struct HandlerPanicked;

/// The response for a handler panic. The panic payload is never logged or returned: it may
/// contain request data.
pub fn panic_response(_payload: Box<dyn std::any::Any + Send + 'static>) -> Response {
    ApiError::internal(HandlerPanicked).into_response()
}

/// Replaces the process-wide panic hook. The default hook prints the panic message, which may
/// contain request data; this one logs the location only, at `error` level. The panicking
/// request still gets a `500` Problem Details response from [`panic_response`].
pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let location = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_default();
        tracing::error!(location, "panic");
    }));
}

/// A JSON body extractor whose every rejection is an [`ApiError`]:
/// wrong content type → `415`, body over the limit → `413`, syntax error → `400`,
/// wrong shape or type → `422` with a JSON Pointer per error.
#[derive(Debug, Clone, Copy, Default)]
pub struct ApiJson<T>(pub T);

impl<T, S> FromRequest<S> for ApiJson<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        if !is_json(request.headers()) {
            return Err(ApiError::UnsupportedMediaType);
        }
        parse_json(&request_bytes(request, state).await?).map(ApiJson)
    }
}

/// An optional JSON request can be omitted by sending zero bytes. A nonempty body still needs
/// the right media type and must deserialize as `T`.
impl<T, S> OptionalFromRequest<S> for ApiJson<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Option<Self>, Self::Rejection> {
        let json = is_json(request.headers());
        let bytes = request_bytes(request, state).await?;
        if bytes.is_empty() {
            return Ok(None);
        }
        if !json {
            return Err(ApiError::UnsupportedMediaType);
        }
        parse_json(&bytes).map(|body| Some(ApiJson(body)))
    }
}

async fn request_bytes<S: Send + Sync>(request: Request, state: &S) -> Result<Bytes, ApiError> {
    Bytes::from_request(request, state)
        .await
        .map_err(|rejection| {
            if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
                ApiError::PayloadTooLarge
            } else {
                ApiError::MalformedRequest
            }
        })
}

fn is_json(headers: &HeaderMap) -> bool {
    let Some(value) = headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let essence = value.split(';').next().unwrap_or_default().trim();
    essence.eq_ignore_ascii_case("application/json")
        || (essence.len() > 5 && essence[essence.len() - 5..].eq_ignore_ascii_case("+json"))
}

/// Parses a JSON body. Syntax errors are `malformed-request`; data errors are
/// `validation-failed` with the pointer of the offending value.
pub fn parse_json<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, ApiError> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let value = serde_path_to_error::deserialize(&mut deserializer).map_err(|err| {
        if err.inner().classify() == serde_json::error::Category::Data {
            ApiError::Validation(vec![FieldError::new(
                json_pointer(err.path()),
                "This value is missing or has the wrong type.",
            )])
        } else {
            ApiError::MalformedRequest
        }
    })?;
    deserializer.end().map_err(|_| ApiError::MalformedRequest)?;
    Ok(value)
}

fn json_pointer(path: &serde_path_to_error::Path) -> String {
    use serde_path_to_error::Segment;
    let mut pointer = String::new();
    for segment in path.iter() {
        pointer.push('/');
        match segment {
            Segment::Seq { index } => pointer.push_str(&index.to_string()),
            Segment::Map { key } => pointer.push_str(&key.replace('~', "~0").replace('/', "~1")),
            Segment::Enum { variant } => {
                pointer.push_str(&variant.replace('~', "~0").replace('/', "~1"))
            }
            Segment::Unknown => pointer.push('-'),
        }
    }
    pointer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, serde::Deserialize)]
    #[allow(dead_code)]
    struct Body {
        name: String,
        tags: Vec<Tag>,
    }

    #[derive(Debug, serde::Deserialize)]
    #[allow(dead_code)]
    struct Tag {
        #[serde(rename = "a/b~c")]
        label: u8,
    }

    #[test]
    fn data_errors_point_at_the_offending_value() {
        let err = parse_json::<Body>(br#"{"name":"x","tags":[{"a/b~c":1},{"a/b~c":"no"}]}"#)
            .expect_err("wrong type");
        let ApiError::Validation(errors) = err else {
            panic!("expected validation, got {err:?}");
        };
        assert_eq!(errors[0].pointer, "/tags/1/a~1b~0c");
        assert!(!errors[0].message.contains("no"));
    }

    #[test]
    fn syntax_errors_and_trailing_data_are_malformed() {
        assert!(matches!(
            parse_json::<Body>(br#"{"name":"#),
            Err(ApiError::MalformedRequest)
        ));
        assert!(matches!(
            parse_json::<Body>(br#"{"name":"x","tags":[]} {}"#),
            Err(ApiError::MalformedRequest)
        ));
    }

    #[test]
    fn json_content_types() {
        let with = |v: &'static str| {
            let mut h = HeaderMap::new();
            h.insert(CONTENT_TYPE, HeaderValue::from_static(v));
            is_json(&h)
        };
        assert!(with("application/json"));
        assert!(with("application/json; charset=utf-8"));
        assert!(with("application/merge-patch+json"));
        assert!(!with("text/plain"));
        assert!(!with("json"));
        assert!(!is_json(&HeaderMap::new()));
    }

    /// Spec §5.3: every `StorageError` maps to one problem type.
    #[test]
    fn storage_errors_map_to_their_problem_types() {
        use ats_core::storage::ContentKind;
        for (err, slug) in [
            (StorageError::NotFound, "not-found"),
            (StorageError::UnsupportedContent, "unsupported-media-type"),
            (
                StorageError::ContentMismatch {
                    declared: ContentKind::Pdf,
                    detected: ContentKind::Png,
                },
                "unsupported-media-type",
            ),
            (StorageError::Empty, "unsupported-media-type"),
            (StorageError::TooLarge { limit: 1 }, "payload-too-large"),
            (
                StorageError::Backend(BackendFailure::Unreachable),
                "upstream-failed",
            ),
            (
                StorageError::Backend(BackendFailure::Status(500)),
                "upstream-failed",
            ),
            (
                StorageError::Backend(BackendFailure::InvalidResponse),
                "upstream-failed",
            ),
            (
                StorageError::Backend(BackendFailure::Io(std::io::ErrorKind::Other)),
                "internal-error",
            ),
            (StorageError::AlreadyExists, "internal-error"),
            (StorageError::InvalidTtl, "internal-error"),
        ] {
            assert_eq!(
                ApiError::from(err).problem_type(),
                format!("urn:talvoro:problem:{slug}"),
                "{err:?}"
            );
        }
    }

    /// AC 15: every `LlmError` maps to the §5.3 type and status, with `Retry-After` where the
    /// client must wait, and a body that never carries the cause.
    #[test]
    fn llm_errors_map_to_their_problem_types() {
        use axum::body::to_bytes;

        let unavailable = || DbError::Unavailable(sqlx::Error::PoolTimedOut);
        let other_db = || DbError::from(sqlx::Error::Protocol("PLANTED host db.internal".into()));
        let cases: Vec<(LlmError, &str, u16, Option<&str>)> = vec![
            (
                LlmError::RateLimited {
                    retry_after: Duration::from_millis(29_500),
                },
                "rate-limited",
                429,
                Some("30"),
            ),
            (
                LlmError::ProviderRateLimited {
                    retry_after: Some(Duration::from_secs(7)),
                },
                "rate-limited",
                429,
                Some("7"),
            ),
            (
                LlmError::ProviderRateLimited { retry_after: None },
                "rate-limited",
                429,
                Some("60"),
            ),
            (
                LlmError::BudgetExhausted {
                    resets_at: "2026-12-01T00:00:00Z".parse().unwrap(),
                    retry_after: Duration::from_secs(49_470),
                },
                "budget-exhausted",
                429,
                Some("49470"),
            ),
            (
                LlmError::InputTooLarge { limit: 10 },
                "payload-too-large",
                413,
                None,
            ),
            (LlmError::AuthenticationFailed, "upstream-failed", 502, None),
            (LlmError::ProviderUnavailable, "upstream-failed", 502, None),
            (LlmError::Timeout, "upstream-failed", 502, None),
            (
                LlmError::ProviderRejected { status: 400 },
                "upstream-failed",
                502,
                None,
            ),
            (LlmError::SchemaViolation, "upstream-failed", 502, None),
            (
                LlmError::Storage(unavailable()),
                "service-unavailable",
                503,
                None,
            ),
            (LlmError::Storage(other_db()), "internal-error", 500, None),
            (LlmError::NotConfigured, "internal-error", 500, None),
            (
                LlmError::Unsupported {
                    capability: "embeddings",
                },
                "internal-error",
                500,
                None,
            ),
        ];
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        for (llm, slug, status, retry_after) in cases {
            let shown = format!("{llm:?}");
            let api = ApiError::from(llm);
            assert_eq!(
                api.problem_type(),
                format!("urn:talvoro:problem:{slug}"),
                "{shown}"
            );
            let response = render(&api, None, None, HeaderMap::new());
            assert_eq!(response.status().as_u16(), status, "{shown}");
            assert_eq!(
                response
                    .headers()
                    .get(RETRY_AFTER)
                    .map(|v| v.to_str().unwrap()),
                retry_after,
                "{shown}"
            );
            let body = runtime
                .block_on(to_bytes(response.into_body(), usize::MAX))
                .unwrap();
            let body = String::from_utf8(body.to_vec()).unwrap();
            assert!(!body.contains("PLANTED") && !body.contains("LLM"), "{body}");
        }
    }

    /// Spec §11 S8a item 13 (lock timeout mapping): a lock timeout answers `503` with a
    /// `Retry-After` of the configured `lock_timeout` rounded up to whole seconds, at least one,
    /// and never `500`; any other database failure is not a lock timeout.
    #[test]
    fn a_lock_timeout_is_a_retryable_503() {
        for (lock_timeout, retry_after) in [
            (Duration::from_secs(2), "2"),
            (Duration::from_millis(2001), "3"),
            (Duration::from_millis(250), "1"),
            (Duration::from_micros(1), "1"),
            (Duration::ZERO, "1"),
            (Duration::from_secs(10), "10"),
        ] {
            let response = render(
                &ApiError::lock_timeout(lock_timeout),
                None,
                None,
                HeaderMap::new(),
            );
            assert_eq!(response.status().as_u16(), 503, "{lock_timeout:?}");
            assert_eq!(
                response.headers()[RETRY_AFTER],
                retry_after,
                "{lock_timeout:?}"
            );
        }
        let from_db = ApiError::from(DbError::LockTimeout);
        assert_eq!(from_db.status().as_u16(), 503);
        assert_eq!(
            from_db.problem_type(),
            "urn:talvoro:problem:service-unavailable"
        );
        assert!(from_db.retry_after().is_some());
        let other = ApiError::from(DbError::from(sqlx::Error::Protocol("PLANTED".into())));
        assert_eq!(other.status().as_u16(), 500);
        assert!(other.retry_after().is_none());
    }

    /// A commit that lost its connection has an unknown outcome and is never the plain,
    /// retryable `service-unavailable`; any failure the database reported rolled back.
    #[test]
    fn a_lost_commit_is_an_unknown_outcome_and_a_reported_failure_is_not() {
        let lost = ApiError::commit_failed(DbError::Unavailable(sqlx::Error::PoolClosed));
        assert_eq!(lost.status().as_u16(), 503);
        assert_eq!(lost.problem_type(), "urn:talvoro:problem:outcome-unknown");
        assert!(lost.retry_after().is_none());
        let timeout = ApiError::commit_failed(DbError::LockTimeout);
        assert_eq!(
            timeout.problem_type(),
            "urn:talvoro:problem:service-unavailable"
        );
        let reported = ApiError::commit_failed(DbError::from(sqlx::Error::Protocol("x".into())));
        assert_eq!(reported.status().as_u16(), 500);
    }

    #[test]
    fn retry_after_rounds_up_to_whole_seconds() {
        let response = render(
            &ApiError::RateLimited {
                retry_after: Duration::from_millis(1500),
            },
            None,
            None,
            HeaderMap::new(),
        );
        assert_eq!(response.headers()[RETRY_AFTER], "2");
    }
}
