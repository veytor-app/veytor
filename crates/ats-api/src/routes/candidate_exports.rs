//! The versioned candidate export (consent and privacy spec §7.5).

use ats_core::auth::permissions::OrgPermission;
use ats_core::ids::CandidateId;
use ats_core::offers;
use ats_core::portal::PortalAccess;
use ats_core::privacy::ExportAudience;
use ats_core::privacy::audit::{Actor, TraceId};
use ats_core::privacy::registry::{self, CandidateRef, ExportContext, ExportFor, PrivacyError};
use ats_core::privacy::requests::RequestedBy;
use ats_core::repo;
use ats_core::storage::ConfiguredStore;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION};
use axum::response::IntoResponse;
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

use crate::app::AppState;
use crate::auth::csrf::cross_site_read;
use crate::auth::portal::PortalSession;
use crate::auth::scope::BusinessUnitScope;
use crate::error::{ApiError, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::resume_matching_contract::{
    ExplanationItem, FitTierName, ParsedProfile, ResumeWarning, SenderAuthentication,
};
use crate::routes::ai_audit_logs::WeightsBody;
use crate::routes::auth::trace_id;
use crate::routes::portal::PortalController;
use crate::routes::screening_questions::ScreeningQuestionBody;
use crate::routes::team::path_id;

/// The schema of the document assembled by the registered candidate data providers.
#[derive(ToSchema)]
pub struct CandidateExport {
    /// Always `talvoro.candidate-export`.
    pub format: String,
    pub version: u32,
    #[schema(format = "date-time")]
    pub generated_at: String,
    pub controller: PortalController,
    pub candidate: ExportCandidate,
    pub consents: Vec<ExportConsent>,
    pub ai_evaluations: Vec<ExportEvaluation>,
    pub requests: Vec<ExportRequest>,
    pub files: Vec<ExportFile>,
    pub applications: Vec<ExportApplication>,
    pub scorecards: ScorecardExport,
    /// The offers sent to the candidate's current contact.
    pub offers: Vec<ExportOffer>,
    pub offers_status: ExportOffersStatus,
    /// Present only when `offers_status` is `partial`.
    #[schema(nullable = false)]
    pub offers_note: Option<String>,
    pub screenings: Vec<ExportScreening>,
    pub resume_parses: Vec<ExportResumeParse>,
    pub inbound_email_receipts: Vec<ExportInboundEmail>,
    /// The match scores of the candidate's applications.
    pub application_fit_evaluations: Vec<ExportFitEvaluation>,
    /// The explanations of those match scores.
    pub fit_explanations: Vec<ExportFitExplanation>,
    pub application_submissions: Vec<ExportSubmission>,
    /// `complete`, or `partial` when `omitted` or `offers_status` says that something was left out.
    pub status: String,
    pub omitted: Vec<ExportOmission>,
}

#[derive(ToSchema)]
pub struct ExportOffer {
    #[schema(required = true)]
    pub letter: Option<String>,
    /// The terms as they were submitted for approval.
    #[schema(required = true)]
    pub terms: Option<Value>,
    #[schema(required = true, format = "date-time")]
    pub sent_at: Option<String>,
}

/// `partial` when an offer sent to an earlier contact is withheld.
#[derive(ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExportOffersStatus {
    Complete,
    Partial,
}

/// One reading of a resume the candidate's record holds.
#[derive(ToSchema)]
pub struct ExportResumeParse {
    /// `pending`, `awaiting_consent`, `succeeded`, or `failed`.
    pub status: String,
    #[schema(format = "date")]
    pub received_on: String,
    /// Null without the active consent it was read under.
    #[schema(required = true)]
    pub profile: Option<ParsedProfile>,
    pub warnings: Vec<ResumeWarning>,
    pub hidden_text_removed: u32,
}

/// One mailed-in message stored for the candidate.
#[derive(ToSchema)]
pub struct ExportInboundEmail {
    #[schema(format = "uuid")]
    pub id: String,
    /// The job the message's address was for.
    #[schema(required = true, format = "uuid")]
    pub job_id: Option<String>,
    /// Whether this message created the candidate.
    pub candidate_created: bool,
    #[schema(format = "date-time")]
    pub created_at: String,
    /// What the mail relay reported; null when a person or another key posted the message.
    #[schema(required = true)]
    pub sender_authentication: Option<SenderAuthentication>,
    #[schema(value_type = Vec<String>)]
    pub document_ids: Vec<uuid::Uuid>,
}

/// The stored match score of one application. Similarities and factors are per mille.
#[derive(ToSchema)]
pub struct ExportFitEvaluation {
    #[schema(format = "uuid")]
    pub application_id: String,
    #[schema(format = "uuid")]
    pub job_id: String,
    pub score_100: u8,
    pub tier: FitTierName,
    pub overall_skill_sim: u16,
    pub recent_skill_sim: u16,
    /// Null when the job has no seniority level.
    #[schema(required = true)]
    pub seniority_fit: Option<u16>,
    pub criteria: Vec<ExportFitCriterion>,
    #[schema(format = "date-time")]
    pub evaluated_at: String,
}

/// The stored explanation of one application's match score.
#[derive(ToSchema)]
pub struct ExportFitExplanation {
    #[schema(format = "uuid")]
    pub application_id: String,
    pub items: Vec<ExplanationItem>,
    /// Claimed quotes that were not found in their source.
    pub downgraded_count: u32,
    #[schema(format = "date-time")]
    pub generated_at: String,
}

#[derive(ToSchema)]
pub struct ExportFitCriterion {
    #[schema(format = "uuid")]
    pub criterion_id: String,
    #[schema(required = true)]
    pub name: Option<String>,
    pub similarity: u16,
    /// Null when the profile has no skill.
    #[schema(required = true)]
    pub best_skill: Option<String>,
    #[schema(required = true)]
    pub best_recent_skill: Option<String>,
    #[schema(required = true)]
    pub months_since_used: Option<u16>,
    pub recency_factor: u16,
}

/// One screening session. An unverified recipient's entry has no `ai_review`, `questions`, or
/// `messages`.
#[derive(ToSchema)]
pub struct ExportScreening {
    pub job_title: String,
    pub channel: String,
    pub status: String,
    #[schema(format = "date-time")]
    pub started_at: String,
    #[schema(required = true, format = "date-time")]
    pub ended_at: Option<String>,
    pub recipient_unverified: bool,
    #[schema(nullable = false)]
    pub ai_review: Option<String>,
    #[schema(nullable = false)]
    pub questions: Option<Vec<ScreeningQuestionBody>>,
    #[schema(nullable = false)]
    pub messages: Option<Vec<ExportScreeningMessage>>,
}

#[derive(ToSchema)]
pub struct ExportScreeningMessage {
    pub direction: String,
    pub role: String,
    pub turn: i32,
    pub content_kind: String,
    #[schema(required = true)]
    pub body: Option<String>,
    /// The provider template sent in place of a text.
    #[schema(required = true)]
    pub template: Option<Value>,
    #[schema(format = "date-time")]
    pub at: String,
    /// An SMS sender is not authenticated by the channel.
    pub sender_unverified: bool,
}

/// One application the candidate sent through a public form and confirmed.
#[derive(ToSchema)]
pub struct ExportSubmission {
    pub reference: String,
    pub job_title: String,
    #[schema(format = "date-time")]
    pub created_at: String,
    #[schema(format = "date-time")]
    pub confirmed_at: String,
    /// `email_link` or `phone_code`.
    pub confirmed_via: String,
    pub submitted_contact: ExportSubmittedContact,
    pub answers: Vec<ExportAnswer>,
    pub privacy_notice: ExportNoticeIdentity,
    /// Purposes the person ticked on the form and the confirmation granted.
    pub purposes: Vec<String>,
}

#[derive(ToSchema)]
pub struct ExportSubmittedContact {
    pub full_name: String,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub linkedin_url: Option<String>,
    pub country_code: Option<String>,
}

#[derive(ToSchema)]
pub struct ExportAnswer {
    pub question: String,
    /// `yes` or `no`.
    pub answer: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct ExportOmission {
    /// `application_submissions`, `candidate_documents`, `resume_parses`,
    /// `application_fit_evaluations` or `ai_audit_entries`.
    pub section: String,
    pub count: u64,
    /// `confirmed_under_previous_address`.
    pub reason: String,
}

/// Submitted content is projected for its authenticated export audience.
#[derive(ToSchema)]
pub struct ScorecardExport {
    pub submissions: Vec<ScorecardExportItem>,
    pub omitted_stages: Vec<ScorecardOmission>,
}

#[derive(serde::Serialize, ToSchema)]
#[serde(untagged)]
pub enum ScorecardExportItem {
    Staff(ats_core::scorecards::VisibleSubmission),
    Candidate(ats_core::scorecards::ExportedSubmission),
}

#[derive(ToSchema)]
pub struct ScorecardOmission {
    #[schema(format = "uuid")]
    pub stage_id: String,
    pub reason: String,
}

#[derive(ToSchema)]
pub struct ExportApplication {
    pub job_title: String,
    pub stage_history: Vec<ExportStageTransition>,
}

#[derive(ToSchema)]
pub struct ExportStageTransition {
    /// Null on the initial transition, which has no source stage.
    #[schema(required = true)]
    pub from_stage: Option<String>,
    pub to_stage: String,
    #[schema(format = "date-time")]
    pub moved_at: String,
}

#[derive(ToSchema)]
pub struct ExportCandidate {
    #[schema(format = "uuid")]
    pub id: String,
    #[schema(format = "uuid")]
    pub business_unit_id: String,
    pub full_name: String,
    /// `null` for a candidate who holds no email.
    pub email: Option<String>,
    pub phone: Option<String>,
    /// The canonical profile URL, or `null`.
    pub linkedin_url: Option<String>,
    pub postal_code: Option<String>,
    /// Which kind of person tax ID is on file, never its value; `null` when none is.
    pub tax_id: Option<ExportTaxId>,
    pub country_code: Option<String>,
    pub locale: String,
    #[schema(format = "date-time")]
    pub created_at: String,
    #[schema(format = "date-time")]
    pub last_activity_at: String,
    #[schema(format = "date-time")]
    pub retention_until: String,
}

#[derive(ToSchema)]
pub struct ExportTaxId {
    /// The kind of the country pack, such as `cpf`.
    pub kind: String,
    /// Always `true`: the value is never stored.
    pub on_file: bool,
}

#[derive(ToSchema)]
pub struct ExportConsent {
    #[schema(format = "uuid")]
    pub id: String,
    pub purpose: String,
    pub action: String,
    pub notice: ExportNoticeIdentity,
    pub source: String,
    pub evidence_message_id: Option<String>,
    #[schema(format = "date-time")]
    pub expires_at: Option<String>,
    #[schema(format = "date-time")]
    pub occurred_at: String,
}

#[derive(ToSchema)]
pub struct ExportNoticeIdentity {
    pub pack: String,
    pub version: u32,
    pub locale: String,
    pub sha256: String,
}

#[derive(ToSchema)]
pub struct ExportEvaluation {
    #[schema(format = "uuid")]
    pub id: String,
    #[schema(format = "uuid")]
    pub consent_id: String,
    pub purpose: String,
    pub feature: String,
    pub provider: String,
    pub model: String,
    pub prompt_version: String,
    pub weights: WeightsBody,
    /// The evaluation payload while it exists. Its shape depends on the feature.
    pub outcome: Option<Value>,
    #[schema(format = "date-time")]
    pub occurred_at: String,
}

#[derive(ToSchema)]
pub struct ExportRequest {
    #[schema(format = "uuid")]
    pub id: String,
    pub kind: String,
    pub status: String,
    #[schema(format = "uuid")]
    pub ai_audit_entry_id: Option<String>,
    pub message: Option<String>,
    pub resolution: Option<String>,
    pub has_response: bool,
    pub requested_by: String,
    #[schema(format = "date-time")]
    pub created_at: String,
    #[schema(format = "date-time")]
    pub due_at: String,
    #[schema(format = "date-time")]
    pub completed_at: Option<String>,
    #[schema(format = "date-time")]
    pub execute_after: Option<String>,
}

#[derive(ToSchema)]
pub struct ExportFile {
    pub kind: String,
    pub size_bytes: u64,
    /// Signed URL valid for one hour.
    pub url: String,
    #[schema(format = "date-time")]
    pub expires_at: String,
    /// Null for a file no application submission sent.
    #[schema(required = true, format = "date-time")]
    pub submission_confirmed_at: Option<String>,
}

pub(crate) fn attachment(document: Value) -> impl IntoResponse {
    (
        [
            (CACHE_CONTROL, "private, no-store"),
            (
                CONTENT_DISPOSITION,
                "attachment; filename=\"veytor-candidate-export.json\"",
            ),
        ],
        Json(document),
    )
}

/// Download the signed-in candidate's own data as JSON.
#[utoipa::path(
    get,
    path = "/v1/portal/export",
    tag = "portal",
    operation_id = "downloadPortalExport",
    params(("Talvoro-Portal-Session-Reference" = String, Header, description = "Reference from the displayed portal overview.")),
    responses(
        (status = 200, description = "The JSON candidate export.", body = CandidateExport,
            headers(("Content-Disposition" = String, description = "An attachment."), ("Cache-Control" = String, description = "private, no-store"))),
        (status = 401, description = "A valid portal session is required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "The request comes from another site (`Sec-Fetch-Site` or `Origin`); or Identity Check Required: the session was opened by a phone code, which never exports directly.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Portal Session Changed: the reference belongs to a different session.", body = ProblemDetails, content_type = "application/problem+json", headers(("Cache-Control" = String, description = "private, no-store"))),
        (status = 422, description = "Validation Failed: the session reference header is missing or empty.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: the candidate's record stayed locked by another change, or too many portal requests are in progress. Nothing was done; retry the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn portal_export(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    headers: HeaderMap,
    session: PortalSession,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = session.admit(&state).await?;
    // The export writes a register row and an audit row, and the portal cookie reaches a
    // top-level cross-site `GET` (`SameSite=Lax`), so refuse one before anything is written.
    if cross_site_read(&headers, state.auth.public_origin.as_deref()) {
        return Err(ApiError::CsrfRejected);
    }
    ctx.require_link_session()?;
    let mut tx = ctx.tenant_tx(PortalAccess::Write).await?;
    ctx.check_session_reference(
        headers
            .get("Talvoro-Portal-Session-Reference")
            .and_then(|value| value.to_str().ok()),
    )?;
    let document = registry::export(
        &mut tx,
        &CandidateRef {
            business_unit_id: ctx.principal.business_unit_id,
            candidate_id: ctx.principal.candidate_id,
            at: state.clock.now(),
        },
        &ExportAudience::Candidate(ctx.principal.clone()),
        RequestedBy::Candidate,
        Actor::Candidate(ctx.principal.candidate_id),
        ExportFor::NewRequest,
        TraceId::parse(trace_id(&request_id)),
        &ExportContext {
            keys: &state.digest_keys,
            store: state
                .storage
                .as_ref()
                .map(ConfiguredStore::store)
                .as_deref(),
            clock: state.clock.as_ref(),
            share_grant: None,
        },
    )
    .await
    .map_err(|error| match error {
        PrivacyError::NotFound | PrivacyError::Anonymized => ApiError::Unauthenticated,
        PrivacyError::IdentityCheckPending => ApiError::Conflict {
            detail: "The request waits for an identity check.",
        },
        PrivacyError::Database(error) => error.into(),
    })?;
    tx.commit().await?;
    Ok(attachment(document))
}

/// Names the open export request this export completes, and the share whose holder staff
/// identified.
#[derive(serde::Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StaffExportRequest {
    /// A request of this candidate that is `open`: staff recorded it, or an identity check
    /// released it. Without it, the export is stored as a new completed request.
    #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
    privacy_request_id: Option<uuid::Uuid>,
    /// A share grant of this candidate, issued under the contact they have now. The export then
    /// lists the answers and signature evidence given through that share; without it, none that
    /// was given through any share.
    #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
    share_grant_id: Option<uuid::Uuid>,
}

/// Generate the same candidate data export for authorized staff.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/export",
    tag = "privacy",
    operation_id = "exportCandidate",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("candidate_id" = String, Path, format = "uuid", description = "The candidate's ID."),
    ),
    request_body(content = Option<StaffExportRequest>, description = "Optional: the open request this export completes, and a share grant."),
    responses(
        (status = 200, description = "The JSON candidate export.", body = CandidateExport,
            headers(("Content-Disposition" = String, description = "An attachment."))),
        (status = 409, description = "Conflict: the named request waits for an identity check or is not an open export of this candidate.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "A staff session is required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Requires privacy.manage and the public Origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The unit or candidate was not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "The candidate's personal data has been erased.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: `share_grant_id` is not a share of this candidate under their current contact. Nothing was written.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn staff_export(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    body: Option<crate::error::ApiJson<StaffExportRequest>>,
) -> Result<impl IntoResponse, ApiError> {
    let candidate_id = CandidateId::from_uuid(path_id(&raw_id)?);
    let unit = scope.business_unit.id;
    let (request, share_grant) = body.map_or((None, None), |body| {
        (body.0.privacy_request_id, body.0.share_grant_id)
    });
    let target = request.map_or(ExportFor::NewRequest, ExportFor::Request);
    let mut tx = scope.ctx.tenant_tx().await?;
    repo::candidates::get(&mut tx, unit, candidate_id)
        .await?
        .ok_or(ApiError::NotFound)?;
    scope.ctx.require(OrgPermission::PrivacyManage)?;
    // `privacy.manage` is users-only, so a key never reaches this line.
    let user_id = scope.ctx.user_id().ok_or(ApiError::Forbidden)?;
    if let Some(grant) = share_grant {
        // Under the export's candidate lock, so the contact cannot change in between.
        let candidate = repo::candidates::get_for_update(&mut tx, unit, candidate_id)
            .await?
            .ok_or(ApiError::NotFound)?;
        // An erased candidate answers `410` from the export below.
        if !candidate.is_anonymized()
            && !offers::is_current_share_grant(&mut tx, &state.digest_keys, &candidate, grant)
                .await?
        {
            return Err(ApiError::Validation(vec![FieldError::with_code(
                "/share_grant_id",
                "export.share_grant_not_current",
                "Name a share of this candidate made under their current contact.",
            )]));
        }
    }
    let document = registry::export(
        &mut tx,
        &CandidateRef {
            business_unit_id: unit,
            candidate_id,
            at: state.clock.now(),
        },
        &ExportAudience::Staff(
            scope
                .ctx
                .staff_principal()
                .ok_or(ApiError::Forbidden)?
                .clone(),
        ),
        RequestedBy::Staff,
        Actor::User(user_id),
        target,
        TraceId::parse(trace_id(&request_id)),
        &ExportContext {
            keys: &state.digest_keys,
            store: state
                .storage
                .as_ref()
                .map(ConfiguredStore::store)
                .as_deref(),
            clock: state.clock.as_ref(),
            share_grant,
        },
    )
    .await
    .map_err(|error| match error {
        PrivacyError::NotFound => ApiError::NotFound,
        PrivacyError::Anonymized => ApiError::CandidateAnonymized,
        PrivacyError::IdentityCheckPending => ApiError::Conflict {
            detail: "The request waits for an identity check.",
        },
        PrivacyError::Database(error) => error.into(),
    })?;
    tx.commit().await?;
    Ok(attachment(document))
}
