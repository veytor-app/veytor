//! The versioned candidate export (consent and privacy spec §7.5).

use ats_core::auth::permissions::OrgPermission;
use ats_core::extensions::license::{EnterpriseFeature, EnterpriseModule};
use ats_core::ids::{CandidateId, OrganizationId};
use ats_core::portal::PortalAccess;
use ats_core::privacy::ExportAudience;
use ats_core::privacy::audit::{Actor, TraceId};
use ats_core::privacy::export::{self, Caller, Export, ExportError, ExportFor};
use ats_core::privacy::registry::{CandidateRef, ExportContext, PrivacyError};
use ats_core::repo;
use ats_core::storage::{ConfiguredStore, ObjectStore};
use ats_core::tenancy::TenantTx;
use axum::Extension;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::response::{IntoResponse, Response};
use futures_util::stream::{self, StreamExt as _};
use serde_json::{Map, Value};
use std::error::Error;
use tokio::sync::{AcquireError, OwnedSemaphorePermit};

use utoipa::ToSchema;

use crate::app::AppState;
use crate::auth::AuthContext;
use crate::auth::csrf::cross_site_read;
use crate::auth::portal::{PortalContext, PortalSession};
use crate::auth::scope::BusinessUnitScope;
use crate::error::{ApiError, ProblemDetails};
use crate::request_id::RequestId;
use crate::resume_matching_contract::{ParsedProfile, ResumeWarning};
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

#[derive(ToSchema)]
pub struct ExportOmission {
    /// `application_submissions`, `resume_parses`, `ai_audit_entries` or `privacy_requests`.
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

/// Who the later transactions of a streamed export run as.
pub(crate) enum ExportSessionContext {
    Portal(Box<PortalContext>),
    Staff(Box<AuthContext>),
}

/// What a streamed export keeps between its transactions.
pub(crate) struct ExportStream {
    pub(crate) state: AppState,
    pub(crate) session: ExportSessionContext,
    pub(crate) audience: ExportAudience,
    pub(crate) actor: Actor,
    pub(crate) trace_id: Option<TraceId>,
    pub(crate) export: Export,
}

impl ExportStream {
    fn organization_id(&self) -> OrganizationId {
        match &self.session {
            ExportSessionContext::Portal(ctx) => ctx.principal.organization_id(),
            ExportSessionContext::Staff(ctx) => ctx.organization_id,
        }
    }
}

/// Where the body is.
enum Step {
    Page {
        after: i64,
        omitted: u64,
        first: bool,
    },
    Done,
}

impl ExportStream {
    /// The portal's share of the pool for one transaction, waited for: the download has begun.
    async fn admission(&self) -> Result<Option<OwnedSemaphorePermit>, AcquireError> {
        match &self.session {
            ExportSessionContext::Portal(_) => self
                .state
                .portal_admission
                .clone()
                .acquire_owned()
                .await
                .map(Some),
            ExportSessionContext::Staff(_) => Ok(None),
        }
    }

    /// A transaction that holds the candidate's row, the first lock of every later step.
    async fn locked_tx(&self) -> Result<TenantTx, ApiError> {
        match &self.session {
            ExportSessionContext::Portal(ctx) => ctx.tenant_tx(PortalAccess::Read).await,
            ExportSessionContext::Staff(ctx) => {
                let mut tx = ctx.guarded_tx(self.state.lock_timeout).await?;
                let reference = self.export.reference();
                repo::ai_audit::lock_candidate(
                    &mut tx,
                    reference.business_unit_id,
                    reference.candidate_id,
                )
                .await?
                .filter(|locked| !locked.anonymized)
                .ok_or(ApiError::NotFound)?;
                Ok(tx)
            }
        }
    }

    /// The next part of the document. Its transaction has committed before any byte of it is
    /// returned.
    async fn part(&self, step: Step) -> Result<(Vec<u8>, Step), Box<dyn Error + Send + Sync>> {
        let Step::Page {
            after,
            omitted,
            first,
        } = step
        else {
            return Ok((Vec::new(), Step::Done));
        };
        let storage = self.state.storage.as_ref().map(ConfiguredStore::store);
        let context = export_context(&self.state, storage.as_deref(), self.organization_id());
        let admission = self.admission().await?;
        let mut tx = self.locked_tx().await?;
        let page = export::page(&mut tx, &self.export, &self.audience, after, &context).await?;
        tx.commit().await?;
        drop(admission);
        let mut bytes = Vec::new();
        let mut first = first;
        for evaluation in &page.evaluations {
            if !first {
                bytes.push(b',');
            }
            first = false;
            serde_json::to_writer(&mut bytes, evaluation)?;
        }
        let omitted = omitted + page.omitted;
        if let Some(after) = page.next_after {
            let next = Step::Page {
                after,
                omitted,
                first,
            };
            return Ok((bytes, next));
        }
        let _admission = self.admission().await?;
        let mut tx = self.locked_tx().await?;
        let caller = Caller {
            audience: &self.audience,
            actor: self.actor,
            trace_id: self.trace_id.clone(),
        };
        let closing = export::finish(&mut tx, &self.export, &caller, omitted, &context).await?;
        tx.commit().await?;
        // The array ends, and the closing members replace the opening brace of their object.
        bytes.extend_from_slice(b"],");
        bytes.extend_from_slice(&serde_json::to_vec(&closing)?[1..]);
        Ok((bytes, Step::Done))
    }
}

/// The attachment: the sections of the first transaction, then the history page by page. A
/// check that fails on the way ends the body there, so the document stays unclosed.
pub(crate) fn attachment(
    mut stream: ExportStream,
    sections: Map<String, Value>,
) -> Result<Response, ApiError> {
    if let ExportSessionContext::Portal(ctx) = &mut stream.session {
        ctx.release_admission();
    }
    let mut opening = serde_json::to_vec(&sections).map_err(ApiError::internal)?;
    // The sections are never empty, so the history follows them after a comma.
    opening.pop();
    opening.extend_from_slice(b",\"ai_evaluations\":[");
    let first = Step::Page {
        after: 0,
        omitted: 0,
        first: true,
    };
    let rest = stream::try_unfold((stream, first), async |(stream, step)| {
        if matches!(step, Step::Done) {
            return Ok(None);
        }
        match stream.part(step).await {
            Ok((bytes, next)) => Ok(Some((Bytes::from(bytes), (stream, next)))),
            Err(error) => {
                // The error names no candidate data: a database or a refused check.
                tracing::warn!(
                    event = "privacy.export.interrupted",
                    organization_id = %stream.organization_id(),
                    %error,
                    "a candidate export stopped before its end"
                );
                Err(std::io::Error::other("the export was interrupted"))
            }
        }
    });
    let body = Body::from_stream(
        stream::once(std::future::ready(Ok::<_, std::io::Error>(Bytes::from(
            opening,
        ))))
        .chain(rest),
    );
    Ok((
        [
            (CONTENT_TYPE, "application/json"),
            (CACHE_CONTROL, "private, no-store"),
            (
                CONTENT_DISPOSITION,
                "attachment; filename=\"veytor-candidate-export.json\"",
            ),
        ],
        body,
    )
        .into_response())
}

pub(crate) fn export_context<'a>(
    state: &'a AppState,
    store: Option<&'a dyn ObjectStore>,
    organization: OrganizationId,
) -> ExportContext<'a> {
    ExportContext {
        keys: &state.digest_keys,
        store,
        clock: state.clock.as_ref(),
        // Decides what a staff membership still gives.
        white_label_rpo: state
            .license_status(organization)
            .allows(EnterpriseFeature::Module(EnterpriseModule::WhiteLabelRpo)),
    }
}

/// Download the signed-in candidate's own data as JSON.
///
/// The document is streamed: when the session ends or the candidate is erased on the way, the
/// body stops unclosed and is not valid JSON. A repeat in the same session is the same request.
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
) -> Result<Response, ApiError> {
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
    let actor = Actor::Candidate(ctx.principal.candidate_id);
    let audience = ExportAudience::Candidate(ctx.principal.clone());
    let trace_id = TraceId::parse(trace_id(&request_id));
    let storage = state.storage.as_ref().map(ConfiguredStore::store);
    let (export, sections) = export::begin(
        &mut tx,
        &CandidateRef {
            business_unit_id: ctx.principal.business_unit_id,
            candidate_id: ctx.principal.candidate_id,
            at: state.clock.now(),
        },
        &Caller {
            audience: &audience,
            actor,
            trace_id: trace_id.clone(),
        },
        ExportFor::NewRequest,
        &export_context(&state, storage.as_deref(), ctx.principal.organization_id()),
    )
    .await
    .map_err(portal_export_error)?;
    tx.commit().await?;
    attachment(
        ExportStream {
            state,
            session: ExportSessionContext::Portal(Box::new(ctx)),
            audience,
            actor,
            trace_id,
            export,
        },
        sections,
    )
}

pub(crate) fn portal_export_error(error: ExportError) -> ApiError {
    match error {
        ExportError::Privacy(PrivacyError::NotFound | PrivacyError::Anonymized)
        | ExportError::SessionEnded
        | ExportError::Forbidden => ApiError::Unauthenticated,
        ExportError::Privacy(PrivacyError::IdentityCheckPending) => ApiError::Conflict {
            detail: "The request waits for an identity check.",
        },
        ExportError::NotOpen => ApiError::Conflict {
            detail: "The request is not an open export.",
        },
        ExportError::Privacy(PrivacyError::Database(error)) => error.into(),
    }
}

/// Names the open export request this export completes.
#[derive(serde::Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StaffExportRequest {
    /// A request of this candidate that is `open`: staff recorded it, or an identity check
    /// released it. Without it, the export is stored as a new completed request.
    #[schema(value_type = String, format = "uuid")]
    privacy_request_id: uuid::Uuid,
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
    request_body(content = Option<StaffExportRequest>, description = "Optional: the open request this export completes."),
    responses(
        (status = 200, description = "The JSON candidate export.", body = CandidateExport,
            headers(("Content-Disposition" = String, description = "An attachment."))),
        (status = 409, description = "Conflict: the named request waits for an identity check or is not an open export of this candidate.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "A staff session is required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Requires privacy.manage and the public Origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The unit or candidate was not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "The candidate's personal data has been erased.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn staff_export(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    body: Option<crate::error::ApiJson<StaffExportRequest>>,
) -> Result<Response, ApiError> {
    let candidate_id = CandidateId::from_uuid(path_id(&raw_id)?);
    let unit = scope.business_unit.id;
    let target = body.map_or(ExportFor::NewRequest, |body| {
        ExportFor::Request(body.0.privacy_request_id)
    });
    let mut tx = scope.ctx.tenant_tx().await?;
    repo::candidates::get(&mut tx, unit, candidate_id)
        .await?
        .ok_or(ApiError::NotFound)?;
    tx.commit().await?;
    scope.ctx.require(OrgPermission::PrivacyManage)?;
    // `privacy.manage` is users-only, so a key never reaches this line.
    let user_id = scope.ctx.user_id().ok_or(ApiError::Forbidden)?;
    let audience = ExportAudience::Staff(
        scope
            .ctx
            .staff_principal()
            .ok_or(ApiError::Forbidden)?
            .clone(),
    );
    let actor = Actor::User(user_id);
    let trace_id = TraceId::parse(trace_id(&request_id));
    let organization = scope.ctx.organization_id;
    let storage = state.storage.as_ref().map(ConfiguredStore::store);
    // Read committed, so the checks see what committed while the locks were waited for.
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let (export, sections) = export::begin(
        &mut tx,
        &CandidateRef {
            business_unit_id: unit,
            candidate_id,
            at: state.clock.now(),
        },
        &Caller {
            audience: &audience,
            actor,
            trace_id: trace_id.clone(),
        },
        target,
        &export_context(&state, storage.as_deref(), organization),
    )
    .await
    .map_err(|error| match error {
        ExportError::Privacy(PrivacyError::NotFound) => ApiError::NotFound,
        ExportError::Privacy(PrivacyError::Anonymized) => ApiError::CandidateAnonymized,
        ExportError::Privacy(PrivacyError::IdentityCheckPending) => ApiError::Conflict {
            detail: "The request waits for an identity check.",
        },
        ExportError::NotOpen => ApiError::Conflict {
            detail: "The request is not an open export.",
        },
        ExportError::SessionEnded => ApiError::Unauthenticated,
        ExportError::Forbidden => ApiError::Forbidden,
        ExportError::Privacy(PrivacyError::Database(error)) => error.into(),
    })?;
    tx.commit().await?;
    attachment(
        ExportStream {
            state,
            session: ExportSessionContext::Staff(Box::new(scope.ctx)),
            audience,
            actor,
            trace_id,
            export,
        },
        sections,
    )
}
