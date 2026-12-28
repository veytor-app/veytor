//! Fast Apply contracts (career-site-and-fast-apply spec §§7.6, 7.8, 7.9), published for clients
//! before the handlers ship. No operation here is served.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::resume_matching_contract::{
    PostingPrincipal, ResumeDocumentChannel, ResumeDocumentReviewStatus, SenderAuthentication,
};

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
    Email,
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

impl From<ats_core::fast_apply::ExportCompleteness> for PrivacyRequestCompleteness {
    fn from(completeness: ats_core::fast_apply::ExportCompleteness) -> Self {
        match completeness {
            ats_core::fast_apply::ExportCompleteness::Complete => Self::Complete,
            ats_core::fast_apply::ExportCompleteness::Partial => Self::Partial,
        }
    }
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

/// The form of the talent pool, which has no job.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct TalentPoolForm {
    pub form_revision: String,
    pub privacy: ApplicationPrivacy,
    pub files: ApplicationFiles,
}

/// The `application` part of a talent pool submission. The contact key is the email.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TalentPoolInput {
    pub full_name: String,
    #[serde(default)]
    #[schema(required = true)]
    pub email: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone_country_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linkedin_url: Option<String>,
    pub locale: JobLanguageName,
    pub form_revision: String,
    /// `talent_pool` is required.
    pub consents: Vec<ApplicationConsentChoice>,
    pub privacy_notice: ApplicationNoticeShown,
    /// The honeypot the form hides. A person leaves it empty.
    pub website: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TalentPoolUpload {
    pub application: TalentPoolInput,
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
    /// Null for a talent pool submission.
    #[schema(required = true)]
    pub job: Option<UnconfirmedSubmissionJob>,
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

#[derive(Clone, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
pub struct ApplicationReferrer {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub display_name: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
pub struct ApplicationReferral {
    pub referrer: ApplicationReferrer,
}

#[derive(Clone, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
pub struct IntakeKnockoutAnswer {
    #[schema(value_type = String, format = "uuid")]
    pub question_id: Uuid,
    pub question: String,
    pub answer: KnockoutAnswerValue,
    pub disqualifying: bool,
}

#[derive(Clone, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
pub struct IntakeKnockout {
    pub flagged: bool,
    pub answers: Vec<IntakeKnockoutAnswer>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
pub struct IntakePrivacyNotice {
    pub pack: String,
    pub version: u32,
    pub locale: JobLanguageName,
    pub sha256: String,
}

/// A key the viewer does not see unmasked is null.
#[derive(Clone, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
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

#[derive(Clone, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
pub struct ApplicationDuplicateHint {
    #[schema(value_type = String, format = "uuid")]
    pub candidate_id: Uuid,
    pub keys: Vec<DuplicateHintKey>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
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

#[derive(Clone, Deserialize, Serialize, ToSchema, PartialEq, Eq)]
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
pub struct RequestedJobReference {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub title: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct CandidateDocumentItem {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub kind: CandidateDocumentKind,
    pub content_kind: ApplicationFileType,
    pub size_bytes: u64,
    /// Null for a viewer who does not see candidate PII, and for an uploaded name that is empty
    /// without its control and format characters.
    #[schema(required = true)]
    pub file_name: Option<String>,
    /// False exactly when the download route answers `403` to this viewer for masking.
    pub can_download: bool,
    #[schema(required = true, value_type = Option<String>, format = "uuid")]
    pub application_id: Option<Uuid>,
    /// Null unless Fast Apply sent the document.
    #[schema(required = true, value_type = Option<String>, format = "uuid")]
    pub submission_id: Option<Uuid>,
    pub channel: ResumeDocumentChannel,
    pub review_status: ResumeDocumentReviewStatus,
    /// Set only for an email the relay key posted.
    #[schema(required = true)]
    pub sender_authentication: Option<SenderAuthentication>,
    /// Set for an inbound email document only.
    #[schema(required = true)]
    pub posted_by: Option<PostingPrincipal>,
    /// The job a mailed-in document's message asked for. Null without one, and for a caller
    /// without `jobs.read` in the business unit.
    #[schema(required = true)]
    pub requested_job: Option<RequestedJobReference>,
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
