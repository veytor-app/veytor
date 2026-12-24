//! Resume parsing and match scoring contracts (resume-parsing-matching-and-explainability spec
//! §§7.1, 7.4–7.6, 7.10). The operations listed in `ResumeMatchingContract` are published for clients
//! before their handlers ship and are not served; the types of the served ones live here too.
//! The fit explanation types are the final shape of §§7.7–7.9, attached to `GET …/fit` now and
//! null until explanations are served.

use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};
use uuid::Uuid;

use crate::error::ProblemDetails;
use crate::fast_apply_contract::CandidateDocumentItem;
use crate::pipeline_contract::PipelineCandidate;
use crate::routes::candidate_exports::ExportOmission;

macro_rules! names {
    ($($(#[$meta:meta])* $name:ident { $($variant:ident,)* })*) => {$(
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($variant,)*
        }
    )*};
}

names! {
    ResumeParseStatus { Pending, AwaitingConsent, Succeeded, Failed, }
    ResumeExtractor { PdfText, DocxText, VisionOcr, }
    ResumeParseFailureCode {
        NoTextLayer,
        Unreadable,
        TooLarge,
        NoText,
        InvalidProfile,
        AiNotConfigured,
        CapabilityUnsupported,
        ProviderError,
    }
    AuthenticityWarningCode { HiddenText, PromptInjection, HiddenTextUnchecked, DelimiterSpoofing, }
    ResumeDocumentChannel { StaffUpload, ApiUpload, FastApply, InboundEmail, }
    ResumeDocumentReviewStatus { Accepted, PendingReview, }
    ResumeDocumentKind { Resume, }
    ResumeContentKind { Pdf, Docx, Jpeg, Png, }
    DocumentReviewDecision { Accept, Reject, }
    DmarcResult { Pass, }
    PostingPrincipalKind { User, ApiKey, }
    MatchSeniorityLevel { Entry, Junior, Mid, Senior, Lead, }
    FitStatus { Scored, Pending, NotScored, }
    FitTierName { High, Medium, Low, }
    FitReason {
        NoConsent,
        NoResume,
        ParsePending,
        ParseFailed,
        NoCriteria,
        NoActiveComponent,
        Stale,
        AiNotConfigured,
        CapabilityUnsupported,
        EvaluationFailed,
    }
    DistanceUnit { Km, Mi, }
    DistanceSource { Candidate, Resume, }
    ExplanationStatus { Pending, Succeeded, Failed, }
    ExplanationDimension { SkillRelevance, ExperienceRelevance, }
    ExplanationPolarity { Supporting, Contradicting, Missing, Unverified, }
    ExplanationEvidence { Verified, Relocated, Unverified, None, }
    PortalApplicationsStatus { Complete, Partial, }
}

/// The closed list of constructs the hidden text rules do not judge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HiddenTextLimitCode {
    MultiShapeCover,
    CompositeClip,
    NonUniformBackground,
    SoftMask,
    GroupAlpha,
    BlendMode,
    AnnotationOverText,
    EmptyGlyph,
    #[serde(rename = "type3_no_paint")]
    Type3NoPaint,
    UnverifiedEncoding,
    PictureBackground,
    VmlShape,
    EmbeddedFont,
    UnplacedLine,
    Photo,
    UnreadConstruct,
}

/// What the inbound relay reported about a message.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct SenderAuthentication {
    pub authserv_id: String,
    pub dmarc: DmarcResult,
    pub header_from_domain: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct PostingPrincipal {
    pub kind: PostingPrincipalKind,
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ResumeUploadOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub application_id: Option<Uuid>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ResumeUpload {
    /// PDF, DOCX, JPEG, or PNG by magic bytes, at most 10 MiB.
    #[schema(value_type = String, format = Binary)]
    pub resume: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<ResumeUploadOptions>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewResumeDocument {
    pub decision: DocumentReviewDecision,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SelectResumeDocument {
    #[schema(value_type = String, format = "uuid")]
    pub document_id: Uuid,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateResumeParse {
    #[schema(value_type = String, format = "uuid")]
    pub document_id: Uuid,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ResumeParseSummary {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub document_id: Uuid,
    pub status: ResumeParseStatus,
    pub extractor: ResumeExtractor,
    #[schema(required = true)]
    pub failure_code: Option<ResumeParseFailureCode>,
    pub warning_codes: Vec<AuthenticityWarningCode>,
    #[schema(format = DateTime)]
    pub created_at: String,
    #[schema(required = true, format = DateTime)]
    pub completed_at: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ResumeParseList {
    #[schema(required = true, value_type = Option<String>, format = "uuid")]
    pub latest_parse_id: Option<Uuid>,
    /// Newest first.
    pub items: Vec<ResumeParseSummary>,
}

/// Offsets are UTF-16 code units into the source text.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ResumePage {
    pub page: u32,
    pub start: u32,
    pub end: u32,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ResumeWarning {
    pub code: AuthenticityWarningCode,
    pub page: u32,
    #[schema(required = true)]
    pub start: Option<u32>,
    #[schema(required = true)]
    pub end: Option<u32>,
    /// Candidate PII. Show it as plain text.
    #[schema(required = true)]
    pub excerpt: Option<String>,
    pub limits: Vec<HiddenTextLimitCode>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ResumeAuthenticity {
    pub warnings: Vec<ResumeWarning>,
    pub hidden_text_removed: u32,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ProfileLocationBody {
    #[schema(required = true)]
    pub country_code: Option<String>,
    #[schema(required = true)]
    pub postal_code: Option<String>,
    #[schema(required = true)]
    pub city: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ProfilePositionBody {
    pub title: String,
    #[schema(required = true)]
    pub employer: Option<String>,
    /// A month, `YYYY-MM`.
    pub start: String,
    /// Null while current.
    #[schema(required = true)]
    pub end: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct SkillWindowBody {
    pub start: String,
    #[schema(required = true)]
    pub end: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ProfileSkillBody {
    pub name: String,
    pub windows: Vec<SkillWindowBody>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ProfileLanguageBody {
    pub language: String,
    #[schema(required = true)]
    pub level: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ParsedProfile {
    pub version: u32,
    pub location: ProfileLocationBody,
    pub positions: Vec<ProfilePositionBody>,
    pub skills: Vec<ProfileSkillBody>,
    pub languages: Vec<ProfileLanguageBody>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ResumeParse {
    #[serde(flatten)]
    pub summary: ResumeParseSummary,
    /// Untrusted text. Show it as plain text.
    #[schema(required = true)]
    pub source_text: Option<String>,
    pub pages: Vec<ResumePage>,
    pub authenticity: ResumeAuthenticity,
    #[schema(required = true)]
    pub profile: Option<ParsedProfile>,
    #[schema(format = Date)]
    pub received_on: String,
    pub masked_fields: Vec<String>,
}

/// The candidate response's `resume` member.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct CandidateResumeSummary {
    #[schema(required = true, value_type = Option<String>, format = "uuid")]
    pub latest_parse_id: Option<Uuid>,
    #[schema(required = true)]
    pub status: Option<ResumeParseStatus>,
    pub authenticity_warning: bool,
    pub pending_review_count: u32,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct InboundEmailResult {
    #[schema(value_type = String, format = "uuid")]
    pub candidate_id: Uuid,
    pub created: bool,
    #[schema(required = true, value_type = Option<String>, format = "uuid")]
    pub job_id: Option<Uuid>,
    #[schema(value_type = Vec<String>)]
    pub document_ids: Vec<Uuid>,
    pub review_status: ResumeDocumentReviewStatus,
}

/// Integers from 0 to 100 that sum to 100.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MatchWeightsBody {
    pub overall_skill: u8,
    pub recent_skill: u8,
    pub seniority: u8,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MatchSettings {
    pub weights: MatchWeightsBody,
    #[schema(minimum = 12, maximum = 60)]
    pub recency_window_months: u8,
    /// Null leaves seniority out of the score.
    #[serde(default)]
    #[schema(required = true)]
    pub seniority_level: Option<MatchSeniorityLevel>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct SimilarityBounds {
    pub floor: f64,
    pub ceiling: f64,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct SeniorityLevelYears {
    pub level: MatchSeniorityLevel,
    pub min_years: u8,
}

/// The stored settings with what "How this score works" shows.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct JobMatchSettings {
    pub weights: MatchWeightsBody,
    #[schema(minimum = 12, maximum = 60)]
    pub recency_window_months: u8,
    #[schema(required = true)]
    pub seniority_level: Option<MatchSeniorityLevel>,
    pub similarity: SimilarityBounds,
    pub seniority_levels: Vec<SeniorityLevelYears>,
    pub candidate_explanation_visible: bool,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct FitSummary {
    pub status: FitStatus,
    /// A decimal from 0.0 to 5.0, for example `3.5`.
    #[schema(required = true)]
    pub score: Option<String>,
    #[schema(required = true)]
    pub score_100: Option<u8>,
    #[schema(required = true)]
    pub tier: Option<FitTierName>,
    /// Null when scored.
    #[schema(required = true)]
    pub reason: Option<FitReason>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct FitSubscores {
    /// Per mille.
    pub overall_skill_sim: u16,
    pub recent_skill_sim: u16,
    /// Null when the job has no seniority level.
    #[schema(required = true)]
    pub seniority_fit: Option<u16>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct FitCriterion {
    #[schema(value_type = String, format = "uuid")]
    pub criterion_id: Uuid,
    pub name: String,
    pub weight: u8,
    pub must_have: bool,
    /// Per mille.
    pub similarity: u16,
    /// Masked for a viewer who does not see candidate PII.
    #[schema(required = true)]
    pub best_skill: Option<String>,
    #[schema(required = true)]
    pub best_recent_skill: Option<String>,
    #[schema(required = true)]
    pub months_since_used: Option<u16>,
    /// Per mille.
    pub recency_factor: u16,
}

// `value` is a distance between two points on the Earth: always finite, so equality is total.
impl Eq for Distance {}

#[derive(Clone, PartialEq, Deserialize, Serialize, ToSchema)]
pub struct Distance {
    /// One decimal.
    pub value: f64,
    pub unit: DistanceUnit,
    pub source: DistanceSource,
}

/// Where a statement was found. The quote is the source's own text.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(tag = "source_type", rename_all = "snake_case")]
pub enum Citation {
    Resume {
        page: u32,
        start: u32,
        end: u32,
        quote: String,
    },
    Transcript {
        start_ms: u64,
        end_ms: u64,
        quote: String,
    },
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ExplanationItem {
    #[schema(value_type = String, format = "uuid")]
    pub criterion_id: Uuid,
    pub dimension: ExplanationDimension,
    pub polarity: ExplanationPolarity,
    /// Masked for a viewer who does not see candidate PII.
    #[schema(required = true)]
    pub statement: Option<String>,
    pub evidence: ExplanationEvidence,
    #[schema(required = true)]
    pub citation: Option<Citation>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct FitExplanation {
    pub status: ExplanationStatus,
    pub items: Vec<ExplanationItem>,
    pub downgraded_count: u32,
    #[schema(required = true, format = DateTime)]
    pub generated_at: Option<String>,
    #[schema(required = true)]
    pub provider: Option<String>,
    #[schema(required = true)]
    pub model: Option<String>,
}

/// Every member an evaluation adds to the summary is null, or empty, unless it is scored.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct FitEvaluation {
    #[serde(flatten)]
    pub summary: FitSummary,
    #[schema(required = true)]
    pub subscores: Option<FitSubscores>,
    #[schema(required = true)]
    pub fit_raw: Option<u16>,
    #[schema(required = true)]
    pub settings: Option<MatchSettings>,
    pub criteria: Vec<FitCriterion>,
    #[schema(required = true, value_type = Option<String>, format = "uuid")]
    pub resume_parse_id: Option<Uuid>,
    #[schema(required = true, value_type = Option<String>, format = "uuid")]
    pub ai_audit_entry_id: Option<Uuid>,
    #[schema(required = true, format = DateTime)]
    pub evaluated_at: Option<String>,
    #[schema(required = true)]
    pub distance: Option<Distance>,
    #[schema(required = true)]
    pub explanation: Option<FitExplanation>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct RankedApplication {
    #[schema(value_type = String, format = "uuid")]
    pub application_id: Uuid,
    pub candidate: PipelineCandidate,
    #[schema(value_type = String, format = "uuid")]
    pub stage_id: Uuid,
    pub fit: FitSummary,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct UnscoredApplication {
    #[schema(value_type = String, format = "uuid")]
    pub application_id: Uuid,
    pub candidate: PipelineCandidate,
    #[schema(value_type = String, format = "uuid")]
    pub stage_id: Uuid,
    pub reason: FitReason,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct JobRanking {
    pub settings: MatchSettings,
    pub preview: bool,
    pub items: Vec<RankedApplication>,
    pub not_scored: Vec<UnscoredApplication>,
    pub pending_count: u64,
    #[schema(required = true)]
    pub next_cursor: Option<String>,
    #[schema(required = true)]
    pub not_scored_next_cursor: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct PortalApplicationJob {
    pub title: String,
}

/// One criterion in plain language. Never a score, a weight, or a rank.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct PortalEvaluationCriterion {
    pub name: String,
    pub dimension: ExplanationDimension,
    /// `unverified` marks a downgraded item: the statement was not found in the resume.
    pub polarity: ExplanationPolarity,
    pub statement: String,
    /// The resume's own words, only when the quote is verified or relocated.
    #[schema(required = true)]
    pub quote: Option<String>,
}

/// The human review request filed on an evaluation.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct PortalEvaluationReview {
    #[schema(value_type = String, format = "uuid")]
    pub request_id: Uuid,
    /// Awaiting identity check, open, scheduled, completed, or rejected.
    pub status: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct PortalEvaluation {
    #[schema(value_type = String, format = "uuid")]
    pub ai_audit_entry_id: Uuid,
    #[schema(format = DateTime)]
    pub evaluated_at: String,
    pub criteria: Vec<PortalEvaluationCriterion>,
    #[schema(required = true)]
    pub human_review: Option<PortalEvaluationReview>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct PortalApplication {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub job: PortalApplicationJob,
    pub business_unit_name: String,
    #[schema(format = DateTime)]
    pub created_at: String,
    /// Null in every phone session, and unless a current explanation may be shown.
    #[schema(required = true)]
    pub evaluation: Option<PortalEvaluation>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct PortalApplicationList {
    pub items: Vec<PortalApplication>,
    /// `partial` when `omitted` says that an evaluation was left out.
    pub status: PortalApplicationsStatus,
    pub omitted: Vec<ExportOmission>,
}

#[utoipa::path(
    get, path = "/v1/portal/applications", tag = "portal",
    operation_id = "listPortalApplications",
    description = "Resume matching contract preview. The signed-in candidate's applications. A phone session never gets an evaluation, and an unenrolled one gets no application.",
    responses(
        (status = 200, description = "Success.", body = PortalApplicationList),
        (status = 401, description = "Unauthenticated: no portal session, or it expired or ended; or the request carries an `Authorization` header.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn list_portal_applications() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents/{document_id}/review", tag = "candidates",
    operation_id = "reviewCandidateDocument",
    description = "Resume matching contract preview. User session only. Requires candidates.manage, and applications.manage when the accept creates an application.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("candidate_id" = String, Path, format = "uuid"), ("document_id" = String, Path, format = "uuid")),
    request_body = ReviewResumeDocument,
    responses(
        (status = 200, description = "Accepted.", body = CandidateDocumentItem),
        (status = 204, description = "Rejected."),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict, job-state-conflict, or pipeline-not-ready.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn review_document() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/inbound-email", tag = "candidates",
    operation_id = "receiveInboundEmail",
    description = "Resume matching contract preview. Requires candidates.manage, or the unit's inbound relay key.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = Option<String>, Query, format = "uuid", description = "The job the address is for.")),
    request_body(content = String, content_type = "message/rfc822", description = "The message, at most 25 MiB."),
    responses(
        (status = 201, description = "Stored for review.", body = InboundEmailResult),
        (status = 200, description = "The earlier result of the same receipt key.", body = InboundEmailResult),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Job-state-conflict or pipeline-not-ready.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 413, description = "Payload too large.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Unsupported-file or validation-failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "When the client may retry."))),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn receive_inbound_email() {}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/match-settings", tag = "jobs",
    operation_id = "getMatchSettings",
    description = "Resume matching contract preview. Requires jobs.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = JobMatchSettings),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn get_match_settings() {}

#[utoipa::path(
    put, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/match-settings", tag = "jobs",
    operation_id = "updateMatchSettings",
    description = "Resume matching contract preview. Requires jobs.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid")),
    request_body = MatchSettings,
    responses(
        (status = 200, description = "Success.", body = JobMatchSettings),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn update_match_settings() {}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/ranking", tag = "jobs",
    operation_id = "getJobRanking",
    description = "Resume matching contract preview. Requires applications.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid"), ("weights" = Option<String>, Query, description = "Preview weights `overall,recent,seniority`. Stores nothing."), ("stage_id" = Option<String>, Query, format = "uuid"), ("cursor" = Option<String>, Query), ("not_scored_cursor" = Option<String>, Query), ("limit" = Option<i32>, Query, minimum = 1, maximum = 100, description = "50 when absent.")),
    responses(
        (status = 200, description = "Success.", body = JobRanking),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid preview weights.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn get_job_ranking() {}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/fit", tag = "pipeline",
    operation_id = "getApplicationFit",
    description = "Resume matching contract preview. Requires applications.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = FitEvaluation),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn get_application_fit() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/fit/evaluate", tag = "pipeline",
    operation_id = "evaluateApplicationFit",
    description = "Resume matching contract preview. Requires applications.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    responses(
        (status = 202, description = "Queued."),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Consent-required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn evaluate_application_fit() {}

#[derive(OpenApi)]
#[openapi(
    paths(
        review_document,
        receive_inbound_email,
        get_match_settings,
        update_match_settings,
        get_job_ranking,
        get_application_fit,
        evaluate_application_fit,
        list_portal_applications,
    ),
    components(schemas(
        CandidateDocumentItem,
        ParsedProfile,
        CandidateResumeSummary,
        MatchSettings,
        FitSummary,
        FitEvaluation,
        FitExplanation,
        ExplanationItem,
        Citation,
        Distance,
    ))
)]
struct ResumeMatchingContract;

/// Adds the unserved operations, marked `x-contract-only`, and the shared schemas.
pub(crate) fn add_to(document: &mut utoipa::openapi::OpenApi) {
    let mut preview = ResumeMatchingContract::openapi();
    for path in preview.paths.paths.values_mut() {
        for operation in [&mut path.get, &mut path.put, &mut path.post]
            .into_iter()
            .flatten()
        {
            operation.extensions = Some(
                [("x-contract-only", serde_json::Value::Bool(true))]
                    .into_iter()
                    .collect(),
            );
        }
    }
    document.merge(preview);
}
