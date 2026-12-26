//! Export and review requests (consent and privacy spec §7.5).

use ats_core::auth::permissions::{OrgPermission, UnitPermission};
use ats_core::email::OutboundEmail;
use ats_core::ids::{AiAuditEntryId, BusinessUnitId, OrganizationId};
use ats_core::portal::PortalAccess;
use ats_core::portal::email_intents;
use ats_core::portal::emails::{self, ReviewNotification};
use ats_core::portal::overview;
use ats_core::privacy::audit::{Actor, AuditEvent, TraceId};
use ats_core::privacy::requests::{
    self, Intake, PrivacyRequest, RequestKind, RequestStatus, RequestedBy, Resolution,
};
use ats_core::repo::candidates::Candidate;
use ats_core::repo::{self, privacy_requests as store};
use ats_core::tenancy::TenantTx;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::AuthContext;
use crate::auth::portal::PortalSession;
use crate::auth::scope::BusinessUnitScope;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::fast_apply_contract::PrivacyRequestCompleteness;
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::team::path_id;

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewKind {
    HumanReview,
    Dispute,
    /// Only in a phone session: it waits for an identity check.
    Export,
    /// Only in a phone session: it waits for an identity check.
    Erasure,
}

impl From<ReviewKind> for RequestKind {
    fn from(value: ReviewKind) -> Self {
        match value {
            ReviewKind::HumanReview => Self::HumanReview,
            ReviewKind::Dispute => Self::Dispute,
            ReviewKind::Export => Self::Export,
            ReviewKind::Erasure => Self::Erasure,
        }
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateReviewRequest {
    /// Reference from the displayed overview; required after session authentication.
    #[serde(
        default,
        deserialize_with = "crate::auth::portal::deserialize_session_reference"
    )]
    #[schema(value_type = String, required = true, min_length = 1)]
    session_reference: Option<String>,
    kind: ReviewKind,
    /// Optional for human review. Must identify an evaluation of this candidate.
    #[schema(value_type = Option<String>, format = "uuid")]
    ai_audit_entry_id: Option<Uuid>,
    /// Required for a review or a dispute; absent for an export or an erasure.
    #[schema(min_length = 1, max_length = 2000)]
    message: Option<String>,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewResolution {
    Confirmed,
    Changed,
    NotApplicable,
}

impl From<ReviewResolution> for Resolution {
    fn from(value: ReviewResolution) -> Self {
        match value {
            ReviewResolution::Confirmed => Self::Confirmed,
            ReviewResolution::Changed => Self::Changed,
            ReviewResolution::NotApplicable => Self::NotApplicable,
        }
    }
}

impl From<Resolution> for ReviewResolution {
    fn from(value: Resolution) -> Self {
        match value {
            Resolution::Confirmed => Self::Confirmed,
            Resolution::Changed => Self::Changed,
            Resolution::NotApplicable => Self::NotApplicable,
        }
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ResolveReview {
    resolution: ReviewResolution,
    #[schema(min_length = 1, max_length = 4000)]
    response: String,
}

#[derive(Serialize, ToSchema)]
pub struct RequestEntry {
    #[schema(value_type = String, format = "uuid")]
    id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    candidate_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    business_unit_id: Uuid,
    /// Export, erasure, human review, or dispute.
    kind: &'static str,
    /// Awaiting identity check, open, scheduled, completed, or rejected.
    status: &'static str,
    /// For a request staff recorded: `in_person`, `phone_call`, `letter`, or `other`.
    received_via: Option<&'static str>,
    /// For a request that left `awaiting_identity_check` or that staff recorded: `staff_check` or
    /// `email_link`.
    identity_confirmed_via: Option<&'static str>,
    #[schema(value_type = Option<String>, format = "uuid")]
    ai_audit_entry_id: Option<Uuid>,
    message: Option<String>,
    resolution: Option<ReviewResolution>,
    #[schema(value_type = Option<String>, format = "uuid")]
    resolved_by: Option<Uuid>,
    /// Candidate or staff.
    requested_by: &'static str,
    #[schema(format = "date-time")]
    created_at: String,
    #[schema(format = "date-time")]
    completed_at: Option<String>,
    #[schema(format = "date-time")]
    due_at: String,
    #[schema(format = "date-time")]
    execute_after: Option<String>,
    /// Set on a completed export. Null otherwise.
    completeness: Option<PrivacyRequestCompleteness>,
    /// An open or scheduled request whose deadline has passed.
    overdue: bool,
}

impl RequestEntry {
    pub(crate) fn new(request: PrivacyRequest, now: Timestamp) -> Self {
        let overdue = request.overdue(now);
        Self {
            id: request.id,
            candidate_id: request.candidate_id.as_uuid(),
            business_unit_id: request.business_unit_id.as_uuid(),
            kind: request.kind.as_str(),
            status: request.status.as_str(),
            received_via: request.intake.received_via.map(|via| via.as_str()),
            identity_confirmed_via: request
                .intake
                .identity_confirmed_via
                .map(|via| via.as_str()),
            ai_audit_entry_id: request.ai_audit_entry_id.map(AiAuditEntryId::as_uuid),
            message: request.message,
            resolution: request.resolution.map(Into::into),
            resolved_by: request.resolved_by.map(|id| id.as_uuid()),
            requested_by: request.requested_by.as_str(),
            created_at: request.created_at.to_string(),
            completed_at: request.completed_at.map(|at| at.to_string()),
            due_at: request.due_at.to_string(),
            execute_after: request.execute_after.map(|at| at.to_string()),
            completeness: request.completeness.map(Into::into),
            overdue,
        }
    }
}

/// A request as a phone session reads it (ADR 0010 section 5): its ID, kind, status, how it
/// arrived, and the dates it was created and completed. Never the message, the evaluation, the
/// answer, who filed it, a deadline or a date the staff set.
#[derive(Serialize, ToSchema)]
pub struct PhoneRequestEntry {
    #[schema(value_type = String, format = "uuid")]
    id: Uuid,
    /// Export, erasure, human review, or dispute.
    kind: &'static str,
    /// Awaiting identity check, open, scheduled, completed, or rejected.
    status: &'static str,
    /// How the request arrived: `portal`, `in_person`, `phone_call`, `letter`, or `other`.
    received_via: &'static str,
    #[schema(format = "date-time")]
    created_at: String,
    /// Always `null`: a date computed from the unit's profile alone would differ from the date
    /// the organization works to.
    due_at: Option<String>,
    #[schema(format = "date-time")]
    completed_at: Option<String>,
}

impl PhoneRequestEntry {
    fn new(request: &PrivacyRequest) -> Self {
        Self {
            id: request.id,
            kind: request.kind.as_str(),
            status: request.status.as_str(),
            received_via: request
                .intake
                .received_via
                .map_or("portal", |via| via.as_str()),
            created_at: request.created_at.to_string(),
            due_at: None,
            completed_at: request.completed_at.map(|at| at.to_string()),
        }
    }
}

/// The body of a request a portal session reads: the full entry in a link session, the status-only
/// projection in a phone session.
#[derive(Serialize, ToSchema)]
#[serde(untagged)]
pub enum PortalRequestBody {
    Full(RequestEntry),
    Phone(PhoneRequestEntry),
}

fn portal_body(request: PrivacyRequest, now: Timestamp, phone: bool) -> PortalRequestBody {
    if phone {
        PortalRequestBody::Phone(PhoneRequestEntry::new(&request))
    } else {
        PortalRequestBody::Full(RequestEntry::new(request, now))
    }
}

#[derive(Serialize, ToSchema)]
pub struct PortalRequestDetail {
    #[serde(flatten)]
    request: PortalRequestBody,
    /// The answer, when staff resolved the request. Only a signed-in link session can read it.
    #[serde(skip_serializing_if = "Option::is_none")]
    response: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct RequestList {
    items: Vec<RequestEntry>,
}

#[derive(Deserialize)]
pub struct UnitFilters {
    status: Option<String>,
    kind: Option<String>,
}

impl UnitFilters {
    fn filter(self) -> Result<store::Filter, ApiError> {
        Ok(store::Filter {
            status: self
                .status
                .as_deref()
                .map(|status| RequestStatus::parse(status).ok_or(ApiError::MalformedRequest))
                .transpose()?,
            kind: self
                .kind
                .as_deref()
                .map(|kind| RequestKind::parse(kind).ok_or(ApiError::MalformedRequest))
                .transpose()?,
            ..Default::default()
        })
    }
}

#[derive(Deserialize)]
pub struct RegisterFilters {
    #[serde(flatten)]
    filters: UnitFilters,
    business_unit_id: Option<Uuid>,
    overdue: Option<bool>,
}

pub(crate) fn validate_text(text: &str, field: &str, max: usize) -> Result<(), ApiError> {
    if text.trim().is_empty() || text.contains('\0') || text.chars().count() > max {
        return Err(ApiError::Validation(vec![FieldError::with_code(
            format!("/{field}"),
            format!("{field}.invalid"),
            format!("Enter 1 to {max} characters."),
        )]));
    }
    Ok(())
}

pub(crate) fn no_store(body: impl Serialize) -> impl IntoResponse {
    ([(CACHE_CONTROL, "private, no-store")], Json(body))
}

async fn prepare_notification(
    tx: &mut TenantTx,
    state: &AppState,
    candidate: &Candidate,
    kind: ReviewNotification,
    id: Uuid,
) -> Result<Option<OutboundEmail>, ApiError> {
    let (Some(_), Some(origin), Some(to)) =
        (&state.email, &state.auth.public_origin, &candidate.email)
    else {
        return Ok(None);
    };
    // The portal hides a withheld request, so the address the candidate holds now is told
    // nothing about it.
    if overview::withheld_from(tx, &state.digest_keys, candidate, id, state.clock.now()).await? {
        return Ok(None);
    }
    let organization = repo::organizations::current(tx)
        .await?
        .ok_or(ApiError::NotFound)?;
    Ok(Some(
        emails::review_notification(kind, id, to, candidate.locale, origin, &organization.slug)
            .map_err(ApiError::internal)?,
    ))
}

fn notify(state: &AppState, id: Uuid, notification: Option<OutboundEmail>) {
    if let (Some(sender), Some(email)) = (state.email.clone(), notification) {
        state.background.spawn(async move {
            if let Err(error) = sender.send(email).await {
                tracing::warn!(
                    request_id = %id,
                    outcome = error.kind(),
                    "privacy request email failed"
                );
            }
        });
    }
}

/// Sends the confirmation the request is still owed, after the response. The intent committed
/// with the request, so a replay after a lost acknowledgment sends what the first attempt could
/// not, and the request is confirmed once.
fn confirm(state: &AppState, organization: OrganizationId, id: Uuid) {
    let (Some(sender), Some(origin)) = (state.email.clone(), state.auth.public_origin.clone())
    else {
        return;
    };
    let (pool, keys, now) = (
        state.pool.clone(),
        state.digest_keys.clone(),
        state.clock.now(),
    );
    state.background.spawn(async move {
        let with = email_intents::Confirmations {
            keys: &keys,
            sender: sender.as_ref(),
            public_origin: &origin,
        };
        if email_intents::deliver_confirmation(&pool, &with, organization, id, now)
            .await
            .is_err()
        {
            tracing::warn!(
                request_id = %id,
                outcome = "database_error",
                "privacy request email failed"
            );
        }
    });
}

/// The `Idempotency-Key` of a portal request write: a UUID the browser generates once per
/// submission and reuses on every retry. Without one the request gets a fresh ID and a retry
/// is a new request, so every client that retries sends it.
fn idempotency_key(headers: &HeaderMap) -> Result<Uuid, ApiError> {
    let Some(value) = headers.get("idempotency-key") else {
        return Ok(Uuid::new_v4());
    };
    value
        .to_str()
        .ok()
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or_else(|| {
            ApiError::Validation(vec![FieldError::new(
                "",
                "The Idempotency-Key header must be a UUID.",
            )])
        })
}

/// Open a request for human review or to dispute candidate data.
///
/// The `Idempotency-Key` header (a UUID, new for each submission) makes a retry safe: a request
/// is stored once per key, with one audit entry, however many times it is sent.
#[utoipa::path(
    post,
    path = "/v1/portal/requests",
    tag = "portal",
    operation_id = "createPortalPrivacyRequest",
    request_body = CreateReviewRequest,
    params(("Idempotency-Key" = Option<String>, Header, format = "uuid",
        description = "A UUID that is new for each submission and reused on every retry of it. The request is stored once per key; a replay answers `200` with it.")),
    responses(
        (status = 200, description = "A replay: a request with this `Idempotency-Key` already exists for the candidate, and this is it. Nothing new was stored and no audit entry was written.", body = RequestEntry),
        (status = 201, description = "The new request and its deadline.", body = RequestEntry),
        (status = 401, description = "A valid portal session is required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "The request must carry the public Origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The evaluation does not belong to this candidate, or the request a replay names was filed under an email or phone the candidate no longer holds.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Portal Session Changed: the reference belongs to a different session. Conflict: the `Idempotency-Key` was already used for a different request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "The request is invalid, or the `Idempotency-Key` header is not a UUID.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable. For `service-unavailable` the candidate's record stayed locked by another change, or too many portal requests are in progress: nothing was done; retry the request with the same `Idempotency-Key`. For `outcome-unknown` the connection was lost while saving: the request may exist. Retry with the same `Idempotency-Key`; it stores the request once and answers `200` with it when the first attempt had committed.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn create_portal_request(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    session: PortalSession,
    headers: HeaderMap,
    ApiJson(input): ApiJson<CreateReviewRequest>,
) -> Result<Response, ApiError> {
    let ctx = session.admit(&state).await?;
    let mut tx = ctx.tenant_tx(PortalAccess::Write).await?;
    ctx.check_session_reference(input.session_reference.as_deref())?;
    let key = idempotency_key(&headers)?;
    let kind = RequestKind::from(input.kind);
    let phone = ctx.principal.proof.is_phone();
    // An export or an erasure is filed only in a phone session, where it waits for an identity
    // check; a link session downloads or erases directly (ADR 0010 section 5).
    let waits = matches!(kind, RequestKind::Export | RequestKind::Erasure);
    if waits && !phone {
        return Err(ApiError::Validation(vec![FieldError::with_code(
            "/kind",
            "kind.direct",
            "Download or erase your data directly after signing in with an email link.",
        )]));
    }
    if waits && (input.message.is_some() || input.ai_audit_entry_id.is_some()) {
        return Err(ApiError::Validation(vec![FieldError::new(
            "/message",
            "An export or an erasure carries no message.",
        )]));
    }
    if !waits && input.message.is_none() {
        return Err(ApiError::Validation(vec![FieldError::with_code(
            "/message",
            "message.invalid",
            "Enter 1 to 2000 characters.",
        )]));
    }
    let unit = ctx.principal.business_unit_id;
    let candidate_id = ctx.principal.candidate_id;
    let evaluation = input.ai_audit_entry_id.map(AiAuditEntryId::from_uuid);
    let candidate = repo::candidates::get_for_update(&mut tx, unit, candidate_id)
        .await?
        .filter(|candidate| !candidate.is_anonymized())
        .ok_or(ApiError::Unauthenticated)?;
    // The candidate is locked, so a replay and its first attempt cannot interleave: a request
    // stored under the candidate's key is the answer. The key is never the request's ID.
    if let Some(stored) = store::find_by_key(&mut tx, unit, candidate_id, key).await? {
        if stored.kind != kind
            || stored.message.as_deref() != input.message.as_deref()
            || stored.ai_audit_entry_id != evaluation
        {
            return Err(ApiError::Conflict {
                detail: "The Idempotency-Key was already used for a different request.",
            });
        }
        let now = state.clock.now();
        let withheld = overview::withheld_requests(&mut tx, &ctx.principal, now).await?;
        if withheld.contains(&stored.id) {
            return Err(ApiError::NotFound);
        }
        tx.commit().await.map_err(ApiError::commit_failed)?;
        confirm(&state, ctx.principal.organization_id(), stored.id);
        return Ok((StatusCode::OK, no_store(portal_body(stored, now, phone))).into_response());
    }
    if waits {
        // One erasure request exists per candidate, and a second export adds nothing while one
        // waits for an identity check or for the organization: the person gets that request.
        let existing = store::list(
            &mut tx,
            store::Filter {
                unit: Some(unit),
                candidate: Some(candidate_id),
                kind: Some(kind),
                ..Default::default()
            },
            state.clock.now(),
        )
        .await?
        .into_iter()
        .find(|request| {
            // An open export with neither field set is an unfinished download.
            kind == RequestKind::Erasure
                || request.status == RequestStatus::AwaitingIdentityCheck
                || (request.status == RequestStatus::Open
                    && (request.intake.received_via.is_some()
                        || request.intake.identity_confirmed_via.is_some()))
        });
        if let Some(existing) = existing {
            let now = state.clock.now();
            tx.commit().await.map_err(ApiError::commit_failed)?;
            return Ok(
                (StatusCode::OK, no_store(portal_body(existing, now, phone))).into_response(),
            );
        }
    }
    if let Some(evaluation) = evaluation {
        if kind != RequestKind::HumanReview {
            return Err(ApiError::Validation(vec![FieldError::new(
                "/ai_audit_entry_id",
                "Only a human review can name an AI evaluation.",
            )]));
        }
        if !store::evaluation_exists(&mut tx, unit, candidate_id, evaluation).await?
            || overview::under_previous_address(
                &mut tx,
                &ctx.principal,
                state.clock.now(),
                evaluation.as_uuid(),
            )
            .await?
        {
            return Err(ApiError::NotFound);
        }
    }
    if let Some(message) = &input.message {
        validate_text(message, "message", 2000)?;
    }
    let country = repo::business_units::get(&mut tx, unit)
        .await?
        .ok_or(ApiError::Unauthenticated)?
        .country_code;
    let now = state.clock.now();
    let id = Uuid::new_v4();
    let request = PrivacyRequest {
        id,
        business_unit_id: unit,
        candidate_id,
        kind,
        status: if waits {
            RequestStatus::AwaitingIdentityCheck
        } else {
            RequestStatus::Open
        },
        ai_audit_entry_id: evaluation,
        message: input.message,
        resolution: None,
        response: None,
        resolved_by: None,
        requested_by: RequestedBy::Candidate,
        due_at: kind.deadline(now, requests::deadlines(&country, candidate.country)?),
        execute_after: None,
        created_at: now,
        completed_at: None,
        intake: Intake::default(),
        completeness: None,
    };
    store::insert_keyed(&mut tx, &request, Some(key)).await?;
    if !waits {
        store::bind_proof(&mut tx, unit, id, ctx.principal.session_id).await?;
    }
    request
        .audit(
            &mut tx,
            Actor::Candidate(candidate_id),
            AuditEvent::PrivacyRequestCreated { request_id: id },
            TraceId::parse(trace_id(&request_id)),
            now,
        )
        .await?;
    // An export or an erasure sends no message: a phone-only candidate has no mailbox, and the
    // portal shows the request's status.
    if !waits && state.email.is_some() && candidate.email.is_some() {
        email_intents::expect_confirmation(&mut tx, id, unit, candidate_id, now).await?;
    }
    tx.commit().await.map_err(ApiError::commit_failed)?;
    confirm(&state, ctx.principal.organization_id(), id);
    Ok((
        StatusCode::CREATED,
        no_store(portal_body(request, now, phone)),
    )
        .into_response())
}

/// Read one of the signed-in candidate's own privacy requests.
#[utoipa::path(
    get,
    path = "/v1/portal/requests/{id}",
    tag = "portal",
    operation_id = "getPortalPrivacyRequest",
    params(("id" = String, Path, format = "uuid", description = "The request ID.")),
    responses(
        (status = 200, description = "The request, with the answer when resolved.", body = PortalRequestDetail),
        (status = 401, description = "A valid portal session is required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The candidate has no such request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: the candidate's record stayed locked by another change, or too many portal requests are in progress. Nothing was done; retry the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_portal_request(
    State(state): State<AppState>,
    session: PortalSession,
    Path(raw_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let ctx = session.admit(&state).await?;
    let mut tx = ctx.tenant_tx(PortalAccess::Read).await?;
    let mut request = store::find(
        &mut tx,
        ctx.principal.business_unit_id,
        path_id(&raw_id)?,
        Some(ctx.principal.candidate_id),
    )
    .await?
    .ok_or(ApiError::NotFound)?;
    let now = state.clock.now();
    let withheld = overview::withheld_requests(&mut tx, &ctx.principal, now).await?;
    if withheld.contains(&request.id) {
        return Err(ApiError::NotFound);
    }
    let phone = ctx.principal.proof.is_phone();
    // A phone session never reads the answer, whoever filed the request.
    let response = request.response.take().filter(|_| !phone);
    tx.commit().await?;
    Ok(no_store(PortalRequestDetail {
        request: portal_body(request, state.clock.now(), phone),
        response,
    }))
}

async fn list(
    mut tx: TenantTx,
    filter: store::Filter,
    now: Timestamp,
) -> Result<RequestList, ApiError> {
    let items = store::list(&mut tx, filter, now)
        .await?
        .into_iter()
        .map(|request| RequestEntry::new(request, now))
        .collect();
    tx.commit().await?;
    Ok(RequestList { items })
}

/// List a business unit's privacy requests, overdue first.
#[utoipa::path(
    get,
    path = "/v1/business-units/{business_unit_id}/privacy-requests",
    tag = "privacy",
    operation_id = "listUnitPrivacyRequests",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("status" = Option<String>, Query, description = "Open, scheduled, completed, or rejected."),
        ("kind" = Option<String>, Query, description = "Export, erasure, human_review, or dispute."),
    ),
    responses(
        (status = 200, description = "The business unit's requests, overdue first.", body = RequestList),
        (status = 400, description = "A filter is invalid.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "A staff session is required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Requires candidates.manage in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The business unit was not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_unit_requests(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    query: Result<Query<UnitFilters>, QueryRejection>,
) -> Result<impl IntoResponse, ApiError> {
    scope
        .ctx
        .require_in(scope.business_unit.id, UnitPermission::CandidatesManage)?;
    let Query(query) = query.map_err(|_| ApiError::MalformedRequest)?;
    let mut filter = query.filter()?;
    filter.unit = Some(scope.business_unit.id);
    Ok(no_store(
        list(scope.ctx.tenant_tx().await?, filter, state.clock.now()).await?,
    ))
}

/// Read the organization's privacy request register, overdue first.
#[utoipa::path(
    get,
    path = "/v1/privacy-requests",
    tag = "privacy",
    operation_id = "listPrivacyRequests",
    params(
        ("business_unit_id" = Option<String>, Query, format = "uuid", description = "Filter by business unit."),
        ("status" = Option<String>, Query, description = "Open, scheduled, completed, or rejected."),
        ("kind" = Option<String>, Query, description = "Export, erasure, human_review, or dispute."),
        ("overdue" = Option<bool>, Query, description = "Filter by whether the request is overdue."),
    ),
    responses(
        (status = 200, description = "The filtered register, overdue first.", body = RequestList),
        (status = 400, description = "A filter is invalid.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "A staff session is required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Requires privacy.read.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_requests(
    State(state): State<AppState>,
    ctx: AuthContext,
    query: Result<Query<RegisterFilters>, QueryRejection>,
) -> Result<impl IntoResponse, ApiError> {
    ctx.require(OrgPermission::PrivacyRead)?;
    let Query(query) = query.map_err(|_| ApiError::MalformedRequest)?;
    let mut filter = query.filters.filter()?;
    filter.unit = query.business_unit_id.map(BusinessUnitId::from_uuid);
    filter.overdue = query.overdue;
    Ok(no_store(
        list(ctx.tenant_tx().await?, filter, state.clock.now()).await?,
    ))
}

/// Resolve an open review request and make the response available in the privacy portal.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/privacy-requests/{id}/resolve",
    tag = "privacy",
    operation_id = "resolvePrivacyRequest",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("id" = String, Path, format = "uuid", description = "The request ID."),
    ),
    request_body = ResolveReview,
    responses(
        (status = 200, description = "The completed request.", body = RequestEntry),
        (status = 401, description = "A staff session is required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Requires candidates.manage in the unit and the public Origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The unit or request was not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "The request is not an open review or dispute.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "The candidate's personal data has been erased.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "The response is invalid.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn resolve_request(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    ApiJson(input): ApiJson<ResolveReview>,
) -> Result<impl IntoResponse, ApiError> {
    const NOT_OPEN: ApiError = ApiError::Conflict {
        detail: "Only open review requests can be resolved.",
    };
    let id = path_id(&raw_id)?;
    let unit = scope.business_unit.id;
    let mut tx = scope.ctx.tenant_tx().await?;
    let existing = store::find(&mut tx, unit, id, None)
        .await?
        .ok_or(ApiError::NotFound)?;
    scope
        .ctx
        .require_in(unit, UnitPermission::CandidatesManage)?;
    validate_text(&input.response, "response", 4000)?;
    if existing.status != RequestStatus::Open || !existing.kind.is_review() {
        return Err(NOT_OPEN);
    }
    let candidate = repo::candidates::get_for_update(&mut tx, unit, existing.candidate_id)
        .await?
        .ok_or(ApiError::NotFound)?;
    if candidate.is_anonymized() {
        return Err(ApiError::CandidateAnonymized);
    }
    // The resolver a record names: the signed-in user, or for a key its creator (audit
    // metadata only; the audit event below names the key itself).
    let user_id = scope.ctx.responsible_user();
    let now = state.clock.now();
    let request = store::resolve(
        &mut tx,
        unit,
        id,
        user_id,
        input.resolution.into(),
        &input.response,
        now,
    )
    .await?
    .ok_or(NOT_OPEN)?;
    request
        .audit(
            &mut tx,
            scope.ctx.actor(),
            AuditEvent::PrivacyRequestResolved { request_id: id },
            TraceId::parse(trace_id(&request_id)),
            now,
        )
        .await?;
    let email = prepare_notification(
        &mut tx,
        &state,
        &candidate,
        ReviewNotification::Resolved,
        id,
    )
    .await?;
    tx.commit().await?;
    notify(&state, id, email);
    Ok(no_store(RequestEntry::new(request, now)))
}
