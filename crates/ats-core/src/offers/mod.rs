//! Offers and their human approval gate (offers spec §7.2 to §7.5; ADR 0015 A1).
//!
//! This module owns every offer transition. Each one locks in the order candidate, application,
//! offer, job, opening, writes with the status it expects in its `WHERE` clause, and records
//! `audit_logs`. The caller owns the guarded transaction and commits.

pub mod access;
pub mod answering;
pub mod delivery;
pub mod dispatch;
pub mod letter;
pub mod links;
mod outbox;
pub(crate) mod privacy;
pub mod recovery;
mod repository;
mod sending;
mod transitions;
mod view;

use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::candidates::identity::DigestKeys;
use crate::db::DbError;
use crate::ids::{
    ApiKeyId, BusinessUnitId, JobId, JobOfferId, JobOpeningId, OrganizationId, UserId,
};
use crate::jobs::{JobStatus, OpeningStatus, drafts::JobIssue};
use crate::repo::candidates::Candidate;
use crate::tenancy::TenantTx;

pub use sending::{Shared, correct_links, ensure_shareable_candidate, resend, send, share};
pub use transitions::{
    Decision, approve, create, recall, reject, reopen, submit, update, withdraw,
};
pub use view::{
    ApprovalView, Delivery, OfferPage, OfferView, PayFinding, Recipient, StaffAnswer, list,
    parse_cursor, pay_findings, pending_for, view, views_for_application,
};

/// The most approvers an offer names.
pub const MAX_APPROVERS: usize = 3;
/// The longest letter and additional terms, in characters.
pub const MAX_LETTER_CHARS: usize = 20_000;
pub const MAX_TERMS_CHARS: usize = 5_000;
/// The longest approval comment, in characters.
pub const MAX_COMMENT_CHARS: usize = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OfferStatus {
    Draft,
    PendingApprover,
    Approved,
    SentToCandidate,
    Accepted,
    Declined,
    Withdrawn,
}

impl OfferStatus {
    pub const ALL: [Self; 7] = [
        Self::Draft,
        Self::PendingApprover,
        Self::Approved,
        Self::SentToCandidate,
        Self::Accepted,
        Self::Declined,
        Self::Withdrawn,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::PendingApprover => "pending_approver",
            Self::Approved => "approved",
            Self::SentToCandidate => "sent_to_candidate",
            Self::Accepted => "accepted",
            Self::Declined => "declined",
            Self::Withdrawn => "withdrawn",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == value)
    }
}

/// The principal of the latest submission. For an API key, `created_by` is the key's creating
/// user, who counts as the submitter for the separation of duties.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Submitter {
    User {
        #[schema(value_type = String, format = "uuid")]
        id: UserId,
    },
    ApiKey {
        #[schema(value_type = String, format = "uuid")]
        id: ApiKeyId,
        #[schema(value_type = String, format = "uuid")]
        created_by: UserId,
    },
}

impl Submitter {
    /// The person behind the submission.
    pub fn user(&self) -> UserId {
        match self {
            Self::User { id } => *id,
            Self::ApiKey { created_by, .. } => *created_by,
        }
    }
}

/// The fields a create or an edit sets. An absent member keeps its value; `Some(None)` clears.
#[derive(Default, Clone)]
pub struct OfferInput {
    pub job_opening_id: Option<JobOpeningId>,
    pub contract_type: Option<String>,
    pub start_date: Option<Option<Date>>,
    pub currency: Option<String>,
    pub base_salary_cents: Option<Option<i64>>,
    pub salary_period: Option<String>,
    pub sign_on_bonus_cents: Option<Option<i64>>,
    pub variable_pay_target_cents: Option<Option<i64>>,
    pub additional_terms: Option<String>,
    pub letter_body: Option<String>,
    pub approver_user_ids: Option<Vec<UserId>>,
    pub expires_in_days: Option<i64>,
}

#[derive(Debug, thiserror::Error)]
pub enum OfferError {
    #[error(transparent)]
    Database(#[from] DbError),
    #[error("offer resource not found")]
    NotFound,
    #[error("candidate anonymized")]
    Anonymized,
    /// The application already has a live offer.
    #[error("a live offer exists")]
    Exists(JobOfferId),
    /// The offer's status does not allow the operation, or another operation changed it first.
    #[error("offer state conflict")]
    State(OfferStatus),
    /// The application is in its job's `rejected`-category stage.
    #[error("the application is rejected")]
    Rejected,
    #[error("job state conflict")]
    JobState(JobStatus),
    #[error("opening state conflict")]
    OpeningState(OpeningStatus),
    /// Another offer reserves the opening.
    #[error("an offer holds the opening")]
    OpeningHeld,
    #[error("invalid offer fields")]
    Invalid(Vec<JobIssue>),
    #[error("offer not ready")]
    NotReady(Vec<JobIssue>),
    #[error("not an approver")]
    NotAnApprover,
    #[error("self approval not allowed")]
    SelfApproval,
    #[error("the offer's recipient changed")]
    RecipientChanged,
    #[error("only a user may send to a changed recipient")]
    RecipientChangeNeedsUser,
}

impl From<sqlx::Error> for OfferError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error.into())
    }
}

/// Who acts, where, and when.
pub struct Context<'a> {
    pub unit: BusinessUnitId,
    pub actor: crate::repo::candidates::CreatedBy,
    pub keys: &'a DigestKeys,
    pub trace_id: Option<crate::privacy::audit::TraceId>,
    pub now: jiff::Timestamp,
}

/// The digest a link or record is bound to (spec §7.16): of the email, or, without one, of the
/// other contact keys under the organization's key.
pub fn contact_binding(
    keys: &DigestKeys,
    organization: OrganizationId,
    candidate: &Candidate,
) -> String {
    use sha2::Digest as _;
    match &candidate.email {
        Some(email) => hex::encode(sha2::Sha256::digest(email.to_lowercase().as_bytes())),
        None => hex::encode(
            keys.contact_binding(
                organization,
                candidate.phone.as_deref(),
                candidate
                    .tax_id
                    .as_ref()
                    .map(|tax_id| (tax_id.kind.as_str(), tax_id.digest.as_bytes())),
                candidate.linkedin_url.as_deref(),
            )
            .as_bytes(),
        ),
    }
}

/// Whether `grant` is a share of this candidate made under the contact they have now (§7.16).
/// The caller holds the candidate's row lock.
pub async fn is_current_share_grant(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    candidate: &Candidate,
    grant: uuid::Uuid,
) -> Result<bool, DbError> {
    let binding = contact_binding(keys, tx.organization_id(), candidate);
    repository::grant_bound_to(
        tx,
        candidate.business_unit_id,
        candidate.id,
        grant,
        &binding,
    )
    .await
}

/// The shared form of a link provenance (§7.16): no digest begins with it.
pub(crate) const SHARED_PROVENANCE: &str = "shared:";

pub(crate) fn is_shared_provenance(provenance: &str) -> bool {
    provenance.starts_with(SHARED_PROVENANCE)
}

/// Whether an offer holds `opening`, or any opening of `job` (spec §7.14). The caller holds the
/// job's row lock; this read takes none on offers.
pub(crate) async fn holds_opening(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    opening: Option<JobOpeningId>,
) -> Result<bool, DbError> {
    repository::opening_held(tx, unit, job, opening, None).await
}

/// Whether any offer, live or not, names one of `openings`, which therefore stays.
pub async fn references_openings(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    openings: &[JobOpeningId],
) -> Result<bool, DbError> {
    repository::openings_referenced(tx, unit, openings).await
}

/// The live offers that block a move of `applications` to a `rejected` stage (spec §7.15).
pub(crate) async fn holding(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    applications: &[Uuid],
) -> Result<Vec<(crate::ids::ApplicationId, JobOfferId)>, DbError> {
    repository::holding(tx, unit, applications).await
}
