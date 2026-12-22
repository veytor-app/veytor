//! Fast Apply contracts (career-site-and-fast-apply spec §§7.6, 7.8, 7.9), published for clients
//! before the handlers ship. No operation here is served.

use serde::{Deserialize, Serialize};
use utoipa::openapi::{RefOr, schema::Schema};
use utoipa::{OpenApi, PartialSchema, ToSchema};
use uuid::Uuid;

use crate::error::ProblemDetails;
use crate::routes::jobs::JobLanguageName;

/// Offered only where the job's Country Pack marks it customary at application.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationTaxIdKind {
    Cpf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationFileType {
    Pdf,
    Docx,
    Jpeg,
    Png,
}

/// The purposes the form offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationConsentPurpose {
    AiScoring,
    TalentPool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum KnockoutAnswerValue {
    Yes,
    No,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationConsentOutcome {
    Granted,
    NoneTicked,
    NotRecorded,
    PortalOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationSubmissionKind {
    Initial,
    Resubmission,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationConfirmedVia {
    EmailLink,
    PhoneCode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationSource {
    Staff,
    TalentRediscovery,
    CareerSite,
    JobBoard,
    Referral,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationIdentityField {
    FullName,
    Email,
    Phone,
    LinkedinUrl,
    TaxId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DuplicateHintKey {
    TaxId,
    LinkedinUrl,
    Phone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CandidateDocumentKind {
    Resume,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum IntakeDropKind {
    Limit,
    Cap,
    Expired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrivacyRequestCompleteness {
    Complete,
    Partial,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ApplicationFormJob {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub title: String,
    pub language: JobLanguageName,
}

/// A knockout question, never its disqualifying answer.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ApplicationFormQuestion {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub question: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ApplicationTaxIdField {
    pub kind: ApplicationTaxIdKind,
    pub label: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ApplicationController {
    pub display_name: String,
    #[schema(required = true)]
    pub privacy_contact_email: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ApplicationPrivacyNotice {
    pub pack: String,
    pub version: u32,
    pub sha256: String,
    pub text: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ApplicationPurposeNotice {
    pub version: u32,
    pub sha256: String,
    pub text: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ApplicationPurpose {
    pub purpose: ApplicationConsentPurpose,
    pub notice: ApplicationPurposeNotice,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ApplicationPrivacy {
    pub controller: ApplicationController,
    pub privacy_notice: ApplicationPrivacyNotice,
    pub purposes: Vec<ApplicationPurpose>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ApplicationFiles {
    pub accepted: Vec<ApplicationFileType>,
    pub max_bytes: u64,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ApplicationForm {
    pub job: ApplicationFormJob,
    pub form_revision: String,
    #[schema(max_items = 10)]
    pub knockout_questions: Vec<ApplicationFormQuestion>,
    #[schema(required = true)]
    pub tax_id: Option<ApplicationTaxIdField>,
    pub privacy: ApplicationPrivacy,
    pub files: ApplicationFiles,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplicationKnockoutAnswer {
    #[schema(value_type = String, format = "uuid")]
    pub question_id: Uuid,
    pub answer: KnockoutAnswerValue,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplicationConsentChoice {
    pub purpose: ApplicationConsentPurpose,
    pub notice_version: u32,
    pub notice_sha256: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplicationNoticeShown {
    pub version: u32,
    pub sha256: String,
}

/// The `application` part. The contact key is the email when given, else the phone.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplicationInput {
    pub full_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone_country_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linkedin_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tax_id: Option<String>,
    pub locale: JobLanguageName,
    pub form_revision: String,
    pub knockout_answers: Vec<ApplicationKnockoutAnswer>,
    pub consents: Vec<ApplicationConsentChoice>,
    pub privacy_notice: ApplicationNoticeShown,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub referral_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utm_source: Option<String>,
    /// The honeypot the form hides. A person leaves it empty.
    pub website: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplicationUpload {
    pub application: ApplicationInput,
    /// PDF, DOCX, JPEG, or PNG by magic bytes, at most 10 MiB.
    #[schema(value_type = String, format = Binary)]
    pub resume: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ApplicationReceipt {
    #[schema(pattern = "^[0-9A-HJKMNP-TV-Z]{4}-[0-9A-HJKMNP-TV-Z]{4}$")]
    pub reference: String,
    /// Null exactly when the request named an email.
    #[schema(required = true)]
    pub confirmation_token: Option<String>,
    /// Null exactly when the request named an email.
    #[schema(required = true)]
    pub challenge_token: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplicationCodeRequest {
    pub confirmation_token: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ApplicationCodeChallenge {
    pub challenge_token: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplicationConfirmationToken {
    pub token: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct UnconfirmedSubmissionJob {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub title: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct UnconfirmedSubmissionDocument {
    /// The submitter's input. Show it as plain text.
    #[schema(required = true)]
    pub file_name: Option<String>,
    pub content_kind: ApplicationFileType,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct SubmittedKnockoutAnswer {
    pub question: String,
    pub answer: KnockoutAnswerValue,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct UnconfirmedSubmission {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub reference: String,
    pub job: UnconfirmedSubmissionJob,
    #[schema(format = DateTime)]
    pub created_at: String,
    pub document: UnconfirmedSubmissionDocument,
    pub knockout_answers: Vec<SubmittedKnockoutAnswer>,
    pub pending_purposes: Vec<ApplicationConsentPurpose>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct UnconfirmedSubmissions {
    pub items: Vec<UnconfirmedSubmission>,
    #[schema(required = true, value_type = Option<String>, format = "uuid")]
    pub linked_submission_id: Option<Uuid>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ApplicationConfirmation {
    #[schema(format = DateTime)]
    pub confirmed_at: String,
    pub consent: ApplicationConsentOutcome,
    pub granted: Vec<ApplicationConsentPurpose>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SubmissionErasureRequest {
    pub email: String,
    /// Must be true: the user checked the person's identity.
    pub identity_checked: bool,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct SubmissionErasureResult {
    pub deleted: u64,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ConfirmationEmailUsage {
    #[schema(format = Date)]
    pub day: String,
    pub daily_ceiling: u32,
    pub sent: u64,
    #[schema(required = true, format = DateTime)]
    pub reached_at: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateConfirmationEmails {
    #[schema(minimum = 100, maximum = 100000)]
    pub daily_ceiling: u32,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct JobIntakeDrop {
    pub reason: IntakeDropKind,
    pub dropped_count: u64,
    #[schema(format = DateTime)]
    pub last_dropped_at: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct JobIntakeDrops {
    pub items: Vec<JobIntakeDrop>,
    #[schema(required = true, format = DateTime)]
    pub confirmation_email_ceiling_reached_at: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ApplicationReferrer {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub display_name: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ApplicationReferral {
    pub referrer: ApplicationReferrer,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct IntakeKnockoutAnswer {
    #[schema(value_type = String, format = "uuid")]
    pub question_id: Uuid,
    pub question: String,
    pub answer: KnockoutAnswerValue,
    pub disqualifying: bool,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct IntakeKnockout {
    pub flagged: bool,
    pub answers: Vec<IntakeKnockoutAnswer>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct IntakePrivacyNotice {
    pub pack: String,
    pub version: u32,
    pub locale: JobLanguageName,
    pub sha256: String,
}

/// A key the viewer does not see unmasked is null.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct IntakeSubmittedContact {
    pub full_name: String,
    #[schema(required = true)]
    pub email: Option<String>,
    #[schema(required = true)]
    pub phone: Option<String>,
    #[schema(required = true)]
    pub linkedin_url: Option<String>,
    #[schema(required = true)]
    pub country_code: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ApplicationDuplicateHint {
    #[schema(value_type = String, format = "uuid")]
    pub candidate_id: Uuid,
    pub keys: Vec<DuplicateHintKey>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ApplicationIntakeSubmission {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub kind: ApplicationSubmissionKind,
    #[schema(format = DateTime)]
    pub created_at: String,
    #[schema(format = DateTime)]
    pub confirmed_at: String,
    pub confirmed_via: ApplicationConfirmedVia,
    #[schema(value_type = String, format = "uuid")]
    pub document_id: Uuid,
    pub knockout: IntakeKnockout,
    pub privacy_notice: IntakePrivacyNotice,
    pub submitted_contact: IntakeSubmittedContact,
    pub identity_mismatch: Vec<ApplicationIdentityField>,
    pub duplicate_hints: Vec<ApplicationDuplicateHint>,
    pub form_revision: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ApplicationIntake {
    pub source: ApplicationSource,
    #[schema(required = true)]
    pub source_detail: Option<String>,
    #[schema(required = true)]
    pub referral: Option<ApplicationReferral>,
    pub knockout_flagged: bool,
    /// Oldest first.
    pub submissions: Vec<ApplicationIntakeSubmission>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct CandidateDocumentItem {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub kind: CandidateDocumentKind,
    pub content_kind: ApplicationFileType,
    pub size_bytes: u64,
    /// Masked for a viewer who does not see candidate PII.
    #[schema(required = true)]
    pub file_name: Option<String>,
    #[schema(required = true, value_type = Option<String>, format = "uuid")]
    pub application_id: Option<Uuid>,
    #[schema(value_type = String, format = "uuid")]
    pub submission_id: Uuid,
    #[schema(format = DateTime)]
    pub created_at: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct CandidateDocumentList {
    /// Newest first.
    pub items: Vec<CandidateDocumentItem>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct CandidateDocumentDownload {
    #[schema(format = "uri")]
    pub url: String,
    #[schema(format = DateTime)]
    pub expires_at: String,
}

/// Response members added to served operations. Optional until the Fast Apply slice serves them.
#[derive(Serialize, ToSchema)]
struct ApplicationIntakeAddition {
    /// Null for an application without submissions.
    intake: Option<ApplicationIntake>,
}

#[derive(Serialize, ToSchema)]
struct PublicJobFormAddition {
    /// The `form_revision` of the application form.
    #[schema(nullable = false)]
    form_revision: Option<String>,
}

#[derive(Serialize, ToSchema)]
struct CompletenessAddition {
    /// Set on a completed export. Null otherwise.
    completeness: Option<PrivacyRequestCompleteness>,
}

#[utoipa::path(
    get, path = "/v1/public/organizations/{organization_slug}/jobs/{job_id}/application-form", tag = "fast-apply",
    operation_id = "getApplicationForm",
    description = "Fast Apply contract preview. Public.",
    params(("organization_slug" = String, Path), ("job_id" = String, Path, format = "uuid"), ("locale" = Option<JobLanguageName>, Query, description = "en-US when absent.")),
    responses(
        (status = 200, description = "Success.", body = ApplicationForm),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn get_application_form() {}

#[utoipa::path(
    post, path = "/v1/public/organizations/{organization_slug}/jobs/{job_id}/applications", tag = "fast-apply",
    operation_id = "submitApplication",
    description = "Fast Apply contract preview. Public. Requires Origin.",
    params(("organization_slug" = String, Path), ("job_id" = String, Path, format = "uuid")),
    request_body(content = ApplicationUpload, content_type = "multipart/form-data"),
    responses(
        (status = 202, description = "Accepted. The same shape in every case.", body = ApplicationReceipt),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Notice-changed or form-changed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 413, description = "Payload too large.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation-failed or unsupported-file.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "When the client may retry."))),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn submit_application() {}

#[utoipa::path(
    post, path = "/v1/public/organizations/{organization_slug}/application-codes", tag = "fast-apply",
    operation_id = "requestApplicationCode",
    description = "Fast Apply contract preview. Public. Requires Origin.",
    params(("organization_slug" = String, Path)),
    request_body = ApplicationCodeRequest,
    responses(
        (status = 202, description = "Accepted. The same shape in every case.", body = ApplicationCodeChallenge),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "When the client may retry."))),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn request_application_code() {}

#[utoipa::path(
    post, path = "/v1/portal/application-confirmations", tag = "fast-apply",
    operation_id = "redeemApplicationConfirmation",
    description = "Fast Apply contract preview. Requires Origin.",
    request_body = ApplicationConfirmationToken,
    responses(
        (status = 200, description = "The confirmation session is open. Nothing is confirmed.", headers(("Set-Cookie" = String, description = "The `__Host-` confirmation session cookie."))),
        (status = 400, description = "Invalid-token.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn redeem_application_confirmation() {}

#[utoipa::path(
    get, path = "/v1/portal/application-submissions", tag = "fast-apply",
    operation_id = "listApplicationSubmissions",
    description = "Fast Apply contract preview. Requires a confirmation session, or a portal session opened by an email link.",
    responses(
        (status = 200, description = "Success.", body = UnconfirmedSubmissions),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn list_application_submissions() {}

#[utoipa::path(
    post, path = "/v1/portal/application-submissions/{submission_id}/confirmation", tag = "fast-apply",
    operation_id = "confirmApplicationSubmission",
    description = "Fast Apply contract preview. Requires a confirmation session, or a portal session opened by an email link. Requires Origin.",
    params(("submission_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = ApplicationConfirmation),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Submission-cap or job-state-conflict.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn confirm_application_submission() {}

#[utoipa::path(
    post, path = "/v1/privacy/application-submission-erasures", tag = "privacy",
    operation_id = "eraseApplicationSubmissions",
    description = "Fast Apply contract preview. Requires a user session with organization-wide privacy.manage.",
    request_body = SubmissionErasureRequest,
    responses(
        (status = 200, description = "Success.", body = SubmissionErasureResult),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn erase_application_submissions() {}

#[utoipa::path(
    get, path = "/v1/privacy/confirmation-emails", tag = "privacy",
    operation_id = "getConfirmationEmails",
    description = "Fast Apply contract preview. Requires privacy.read.",
    responses(
        (status = 200, description = "Success.", body = ConfirmationEmailUsage),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn get_confirmation_emails() {}

#[utoipa::path(
    put, path = "/v1/privacy/confirmation-emails", tag = "privacy",
    operation_id = "updateConfirmationEmails",
    description = "Fast Apply contract preview. Requires privacy.manage.",
    request_body = UpdateConfirmationEmails,
    responses(
        (status = 200, description = "Success.", body = ConfirmationEmailUsage),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn update_confirmation_emails() {}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/intake-drops", tag = "fast-apply",
    operation_id = "getJobIntakeDrops",
    description = "Fast Apply contract preview. Requires applications.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = JobIntakeDrops),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn get_job_intake_drops() {}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents", tag = "candidates",
    operation_id = "listCandidateDocuments",
    description = "Fast Apply contract preview. Requires candidates.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("candidate_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = CandidateDocumentList),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn list_candidate_documents() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/documents/{document_id}/download", tag = "candidates",
    operation_id = "downloadCandidateDocument",
    description = "Fast Apply contract preview. Requires candidates.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("candidate_id" = String, Path, format = "uuid"), ("document_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "A signed URL valid for 5 minutes.", body = CandidateDocumentDownload),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn download_candidate_document() {}

#[derive(OpenApi)]
#[openapi(
    paths(
        get_application_form,
        submit_application,
        request_application_code,
        redeem_application_confirmation,
        list_application_submissions,
        confirm_application_submission,
        erase_application_submissions,
        get_confirmation_emails,
        update_confirmation_emails,
        get_job_intake_drops,
        list_candidate_documents,
        download_candidate_document,
    ),
    components(schemas(ApplicationIntake, PrivacyRequestCompleteness)),
    tags((name = "fast-apply", description = "Fast Apply contract preview.")),
)]
struct FastApplyContract;

/// Adds the unserved operations, marked `x-contract-only`, and the future response members.
pub(crate) fn add_to(document: &mut utoipa::openapi::OpenApi) {
    let mut preview = FastApplyContract::openapi();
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

    let components = document.components.as_mut().expect("API components");
    for (target, addition) in [
        ("PipelineApplication", ApplicationIntakeAddition::schema()),
        ("PublicJobBody", PublicJobFormAddition::schema()),
        ("RequestEntry", CompletenessAddition::schema()),
        ("PortalPrivacyRequest", CompletenessAddition::schema()),
    ] {
        let RefOr::T(Schema::Object(mut addition)) = addition else {
            unreachable!("a response addition is an object schema")
        };
        // Not required: a served response does not have the member yet.
        addition.required.clear();
        let Some(RefOr::T(schema)) = components.schemas.get_mut(target) else {
            unreachable!("{target} is a component")
        };
        // A flattened body is an `allOf`; its own members are the last object.
        let object = match schema {
            Schema::Object(object) => Some(object),
            Schema::AllOf(all) => all.items.iter_mut().rev().find_map(|item| match item {
                RefOr::T(Schema::Object(object)) => Some(object),
                _ => None,
            }),
            _ => None,
        };
        object
            .unwrap_or_else(|| unreachable!("{target} is an object schema"))
            .properties
            .append(&mut addition.properties);
    }

    let verify = document
        .paths
        .paths
        .get_mut("/v1/portal/codes/verify")
        .and_then(|path| path.post.as_mut())
        .expect("code verification");
    verify.description.get_or_insert_with(String::new).push_str(
        "\n\nContract preview: the code of a Fast Apply submission confirms it, answers with \
             `ApplicationConfirmation`, and sets no portal cookie.",
    );
}
