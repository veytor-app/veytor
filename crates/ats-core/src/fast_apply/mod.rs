//! Fast Apply (career-site-and-fast-apply spec §§5.4–5.12, 7.6): the storage types and the
//! operations that use them.
//!
//! The JSON columns reject unknown members, and every optional member has a default, so a row
//! written before a member existed still reads. Types that hold candidate PII have no `Debug`.

pub mod apply;
pub mod codes;
pub mod confirmation;
pub mod confirmation_queue;
pub mod delivery;
pub(crate) mod dispose;
pub mod email;
pub mod form;
pub mod intake;
pub(crate) mod privacy;
pub mod purge;
pub mod session;
pub mod staff;
pub mod staff_erasure;
pub mod talent_pool;
pub mod upload;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::country_packs::privacy::{NoticeLocale, Purpose};
use crate::db::DbError;
use crate::ids::{
    ApplicationSubmissionId, BusinessUnitId, CandidateDocumentId, CandidateId, JobId,
};
use crate::jobs::{DisqualifyingAnswer, accepts_applications};
use crate::repo;
use crate::tenancy::TenantTx;

/// Whether `job` of `unit` takes applications: it is open and the unit is not archived. Plain
/// reads that lock nothing, for what is about to send a code or a confirmation email: a send
/// that overlaps the closing or the archive may go out, and the confirmation refuses it.
async fn takes_applications(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
) -> Result<bool, DbError> {
    let job = repo::jobs::get(tx, unit, job).await?;
    Ok(job.is_some_and(|job| accepts_applications(&job))
        && !repo::business_units::is_archived(tx, unit).await?)
}

/// A closed set of stored names.
macro_rules! stored_names {
    ($($(#[$meta:meta])* $name:ident { $($variant:ident = $text:literal,)* })*) => {$(
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $text)] $variant,)*
        }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant,)*];

            /// The stored and serialized name.
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)*
                }
            }

            /// The value named `value` exactly, or `None`.
            pub fn parse(value: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|v| v.as_str() == value)
            }
        }
    )*};
}
pub(crate) use stored_names;

stored_names! {
    /// The kind of a candidate document (§5.5).
    DocumentKind { Resume = "resume", }
    /// The kind of a stored document, from its magic bytes (§5.5).
    DocumentContentKind { Pdf = "pdf", Docx = "docx", Jpeg = "jpeg", Png = "png", }
    /// What a submission's confirmation did (§5.7).
    SubmissionKind { Initial = "initial", Resubmission = "resubmission", }
    /// Which key a submission is proven by (§5.7).
    ContactKeyKind { Email = "email", Phone = "phone", }
    /// How a submission was confirmed (§5.7).
    ConfirmedVia { EmailLink = "email_link", PhoneCode = "phone_code", }
    /// A submission's own attribution (§5.7, §7.7).
    SubmissionSource { CareerSite = "career_site", JobBoard = "job_board", Referral = "referral", }
    /// A submitted field that differs from the candidate's stored value (§7.8).
    IdentityField {
        FullName = "full_name",
        Email = "email",
        Phone = "phone",
        LinkedinUrl = "linkedin_url",
        TaxId = "tax_id",
    }
    /// Why a submission to a job was dropped (§5.10).
    IntakeDropReason { Limit = "limit", Cap = "cap", Expired = "expired", }
    /// What a portal link is for (§5.9).
    PortalLinkKind { SignIn = "sign_in", ApplicationConfirmation = "application_confirmation", }
    /// Whether an export left anything out (§5.7).
    ExportCompleteness { Complete = "complete", Partial = "partial", }
}

/// `application_submissions.submitted_contact`: what the form sent, normalized. Candidate PII.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubmittedContact {
    pub full_name: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub phone: Option<String>,
    #[serde(default)]
    pub linkedin_url: Option<String>,
    #[serde(default)]
    pub country_code: Option<String>,
}

/// `application_submissions.upload`: the resume a submission holds. The file name is candidate
/// PII.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubmissionUpload {
    pub object_key: String,
    pub content_kind: DocumentContentKind,
    pub size_bytes: u64,
    pub sha256: String,
    #[serde(default)]
    pub file_name: Option<String>,
}

/// One entry of `application_submissions.knockout_answers`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnockoutAnswer {
    pub question_id: Uuid,
    /// The question as the form showed it.
    pub question: String,
    pub answer: DisqualifyingAnswer,
    pub disqualifying: bool,
}

/// `application_submissions.privacy_notice`: the notice the form showed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShownPrivacyNotice {
    pub pack: String,
    pub version: u32,
    pub locale: NoticeLocale,
    pub sha256: String,
}

/// One entry of `application_submissions.pending_consents`: ticked and not yet granted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingConsent {
    pub purpose: Purpose,
    pub notice_pack_id: String,
    pub notice_version: u32,
    pub notice_sha256: String,
    pub locale: NoticeLocale,
}

/// A row of `candidate_documents` (§5.5).
#[derive(Clone, PartialEq, Eq)]
pub struct CandidateDocument {
    pub id: CandidateDocumentId,
    pub business_unit_id: BusinessUnitId,
    pub candidate_id: CandidateId,
    pub application_id: Option<Uuid>,
    pub kind: DocumentKind,
    pub object_key: String,
    pub content_kind: DocumentContentKind,
    pub size_bytes: u64,
    pub sha256: String,
    pub file_name: Option<String>,
    pub created_at: Timestamp,
}

/// What a confirmation sets on a submission, all at once (§7.6).
#[derive(Clone, PartialEq, Eq)]
pub struct SubmissionConfirmation {
    pub candidate_id: CandidateId,
    pub application_id: Uuid,
    pub document_id: CandidateDocumentId,
    pub kind: SubmissionKind,
    pub confirmed_at: Timestamp,
    pub confirmed_via: ConfirmedVia,
    pub identity_mismatch: Vec<IdentityField>,
}

/// A row of `application_submissions` (§5.7).
#[derive(Clone, PartialEq, Eq)]
pub struct ApplicationSubmission {
    pub id: ApplicationSubmissionId,
    pub business_unit_id: BusinessUnitId,
    /// `None` for a talent pool submission.
    pub job_id: Option<JobId>,
    /// Eight Crockford base-32 characters, shown as `XXXX-XXXX`. Not a credential.
    pub reference: String,
    pub contact_key_kind: ContactKeyKind,
    pub contact_key_digest: [u8; 32],
    pub submitted_contact: SubmittedContact,
    /// The tax ID's kind and keyed digest; the value is never stored.
    pub tax_id: Option<(String, [u8; 32])>,
    pub upload: SubmissionUpload,
    pub confirmation_token_sha256: Option<String>,
    pub knockout_answers: Vec<KnockoutAnswer>,
    pub knockout_flagged: bool,
    pub privacy_notice: ShownPrivacyNotice,
    pub form_revision: String,
    pub source: SubmissionSource,
    pub source_detail: Option<String>,
    pub pending_consents: Vec<PendingConsent>,
    /// `None` until the person proves the contact key.
    pub confirmation: Option<SubmissionConfirmation>,
    pub created_at: Timestamp,
}

/// Counts one dropped submission of `job`, with nothing that says whose it was (§5.10).
pub(crate) async fn count_drop(
    tx: &mut crate::tenancy::TenantTx,
    unit: crate::ids::BusinessUnitId,
    job: crate::ids::JobId,
    reason: IntakeDropReason,
    at: jiff::Timestamp,
) -> Result<(), crate::db::DbError> {
    crate::repo::record_query(COUNT_DROP);
    sqlx::query(COUNT_DROP)
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(reason.as_str())
        .bind(crate::repo::micros(at))
        .execute(tx.conn())
        .await?;
    Ok(())
}

const COUNT_DROP: &str = "INSERT INTO job_intake_drops AS d
    (organization_id, business_unit_id, job_id, reason, dropped_count, last_dropped_at)
VALUES ($1, $2, $3, $4, 1, to_timestamp($5::float8 / 1000000))
ON CONFLICT (job_id, reason) DO UPDATE
    SET dropped_count = d.dropped_count + 1, last_dropped_at = EXCLUDED.last_dropped_at
    WHERE /*tenant*/d.organization_id = $1";
