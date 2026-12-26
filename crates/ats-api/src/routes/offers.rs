//! Offers and their approval gate (offers spec §7.2).

use ats_core::auth::permissions::{OrgPermission, UnitPermission};
use ats_core::extensions::pii::PiiField;
use ats_core::ids::{
    ApiKeyId, ApplicationId, BusinessUnitId, JobId, JobOfferId, JobOpeningId, UserId,
};
use ats_core::offers::links::OfferLink;
use ats_core::offers::{
    self, Context, Decision, OfferError, OfferInput, OfferStatus, Submitter, dispatch,
};
use ats_core::privacy::audit::TraceId;
use ats_core::repo;
use ats_core::repo::candidates::CreatedBy;
use ats_core::tenancy::TenantTx;
use axum::extract::{Path, Query, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{AuthContext, BusinessUnitScope, Principal};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::offer_contract::{
    OfferDelivery, OfferDeliveryKind, OfferDeliverySkipReason, OfferDeliveryStatus,
    OfferLinkDelivery, SendOfferRequest, ShareOfferRequest, SharedOffer,
};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::jobs::{CreatedByBody, created_by_body, job_id};
use crate::routes::patch::present;

const DEFAULT_LIMIT: u32 = 25;
const MAX_LIMIT: u32 = 100;

/// An offer's fields. Every member is optional; only `job_opening_id` is required to create.
/// In an edit, an absent member keeps its value and `null` clears a date or an amount.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct OfferFields {
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "uuid")]
    job_opening_id: Option<Uuid>,
    #[serde(default)]
    contract_type: Option<String>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, format = Date)]
    start_date: Option<Option<String>>,
    #[serde(default)]
    currency: Option<String>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<i64>)]
    base_salary_cents: Option<Option<i64>>,
    #[serde(default)]
    salary_period: Option<String>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<i64>)]
    sign_on_bonus_cents: Option<Option<i64>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<i64>)]
    variable_pay_target_cents: Option<Option<i64>>,
    #[serde(default)]
    additional_terms: Option<String>,
    #[serde(default)]
    letter_body: Option<String>,
    #[serde(default)]
    #[schema(value_type = Option<Vec<String>>)]
    approver_user_ids: Option<Vec<Uuid>>,
    #[serde(default)]
    expires_in_days: Option<i64>,
}

impl OfferFields {
    fn input(self) -> Result<OfferInput, ApiError> {
        let start_date = match self.start_date {
            None => None,
            Some(None) => Some(None),
            Some(Some(text)) => Some(Some(
                text.parse::<Date>()
                    .ok()
                    // PostgreSQL holds no date as early as the earliest one this type does.
                    .filter(|date| date.year() >= 1)
                    .ok_or_else(|| {
                        ApiError::Validation(vec![FieldError::new(
                            "/start_date",
                            "Use YYYY-MM-DD.",
                        )])
                    })?,
            )),
        };
        Ok(OfferInput {
            job_opening_id: self.job_opening_id.map(JobOpeningId::from_uuid),
            contract_type: self.contract_type,
            start_date,
            currency: self.currency,
            base_salary_cents: self.base_salary_cents,
            salary_period: self.salary_period,
            sign_on_bonus_cents: self.sign_on_bonus_cents,
            variable_pay_target_cents: self.variable_pay_target_cents,
            additional_terms: self.additional_terms,
            letter_body: self.letter_body,
            approver_user_ids: self
                .approver_user_ids
                .map(|ids| ids.into_iter().map(UserId::from_uuid).collect()),
            expires_in_days: self.expires_in_days,
        })
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct OfferApprovalRequest {
    revision: i32,
    /// The `recipient.tag` of the offer the approver read.
    recipient_tag: String,
    #[serde(default)]
    comment: Option<String>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct OfferRejectionRequest {
    revision: i32,
    #[serde(default)]
    comment: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct OfferCandidate {
    #[schema(value_type = String, format = "uuid")]
    id: Uuid,
    #[schema(required = true)]
    full_name: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct OfferContractType {
    id: String,
    label: String,
}

#[derive(Serialize, ToSchema)]
pub struct OfferPayFinding {
    code: &'static str,
    /// `warn` or `info`. A finding never blocks.
    severity: &'static str,
}

#[derive(Serialize, ToSchema)]
pub struct OfferApprover {
    #[schema(value_type = String, format = "uuid")]
    user_id: Uuid,
    display_name: String,
    revision: i32,
    #[schema(required = true)]
    decision: Option<String>,
    #[schema(required = true, format = DateTime)]
    decided_at: Option<String>,
    #[schema(required = true)]
    comment: Option<String>,
    self_approved: bool,
}

#[derive(Serialize, ToSchema)]
pub struct OfferRecipient {
    has_email: bool,
    #[schema(required = true)]
    email: Option<String>,
    /// Null in `draft`.
    #[schema(required = true)]
    tag: Option<String>,
    changed_since_submission: bool,
}

/// The candidate's answer. Null until the candidate accepts or declines.
#[derive(Serialize, ToSchema)]
pub struct OfferAnswer {
    status: OfferStatus,
    #[schema(format = DateTime)]
    answered_at: String,
    #[schema(required = true)]
    signature_name: Option<String>,
    #[schema(required = true, format = DateTime)]
    signed_at: Option<String>,
    #[schema(required = true)]
    decline_reason: Option<String>,
    #[schema(required = true)]
    decline_note: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct Offer {
    #[schema(value_type = String, format = "uuid")]
    id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    application_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    job_id: Uuid,
    candidate: OfferCandidate,
    #[schema(value_type = String, format = "uuid")]
    job_opening_id: Uuid,
    status: OfferStatus,
    revision: i32,
    contract_type: OfferContractType,
    #[schema(required = true, format = Date)]
    start_date: Option<String>,
    #[schema(required = true)]
    currency: Option<String>,
    #[schema(required = true)]
    base_salary_cents: Option<i64>,
    #[schema(required = true)]
    salary_period: Option<String>,
    #[schema(required = true)]
    sign_on_bonus_cents: Option<i64>,
    #[schema(required = true)]
    variable_pay_target_cents: Option<i64>,
    #[schema(required = true)]
    additional_terms: Option<String>,
    #[schema(required = true)]
    letter_body: Option<String>,
    #[schema(required = true)]
    rendered_letter: Option<String>,
    #[schema(required = true)]
    letter_sha256: Option<String>,
    pay_findings: Vec<OfferPayFinding>,
    /// The current revision's approvers.
    approvers: Vec<OfferApprover>,
    /// The rows of earlier revisions.
    approvals_history: Vec<OfferApprover>,
    #[schema(required = true)]
    submitted_by: Option<Submitter>,
    #[schema(required = true, format = DateTime)]
    submitted_at: Option<String>,
    recipient: OfferRecipient,
    #[schema(required = true, format = DateTime)]
    approved_at: Option<String>,
    expires_in_days: i16,
    #[schema(required = true, format = DateTime)]
    sent_at: Option<String>,
    #[schema(required = true, format = DateTime)]
    expires_at: Option<String>,
    /// How the current link version reached the candidate.
    #[schema(required = true)]
    link_delivery: Option<OfferLinkDelivery>,
    /// The candidate's emails about the offer.
    deliveries: Vec<OfferDelivery>,
    #[schema(required = true)]
    answer: Option<OfferAnswer>,
    created_by: CreatedByBody,
    #[schema(format = DateTime)]
    created_at: String,
    #[schema(format = DateTime)]
    updated_at: String,
}

#[derive(Serialize, ToSchema)]
pub struct OfferList {
    items: Vec<Offer>,
}

#[derive(Serialize, ToSchema)]
pub struct OfferPage {
    items: Vec<Offer>,
    #[schema(required = true)]
    next_cursor: Option<String>,
}

#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub struct OfferFilters {
    status: Option<OfferStatus>,
    #[param(value_type = Option<String>, format = "uuid")]
    job_id: Option<String>,
    cursor: Option<String>,
    #[param(minimum = 1, maximum = 100)]
    limit: Option<u32>,
}

#[derive(Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub struct MyOfferApprovalFilters {
    cursor: Option<String>,
}

fn body(state: &AppState, ctx: &AuthContext, view: offers::OfferView) -> Result<Offer, ApiError> {
    let unit = view.business_unit_id;
    let masker = state.extensions.pii_masker.as_ref();
    let mask = |field, text: Option<String>| {
        text.and_then(|text| masker.mask(ctx.viewer(), unit, field, &text).into_option())
    };
    let approver = |row: offers::ApprovalView| OfferApprover {
        user_id: row.user_id.as_uuid(),
        display_name: row.display_name,
        revision: row.revision,
        decision: row.decision,
        decided_at: row.decided_at.map(|at| at.to_string()),
        comment: row.comment,
        self_approved: row.self_approved,
    };
    let creator = view.created_by["id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
        .and_then(|id| match view.created_by["kind"].as_str() {
            Some("user") => Some(CreatedBy::User(UserId::from_uuid(id))),
            Some("api_key") => Some(CreatedBy::ApiKey(ApiKeyId::from_uuid(id))),
            _ => None,
        })
        .ok_or_else(|| ApiError::internal("invalid stored offer principal"))?;
    Ok(Offer {
        id: view.id.as_uuid(),
        application_id: view.application_id.as_uuid(),
        job_id: view.job_id.as_uuid(),
        candidate: OfferCandidate {
            id: view.candidate_id,
            full_name: mask(PiiField::FullName, view.candidate_name),
        },
        job_opening_id: view.job_opening_id,
        status: view.status,
        revision: view.revision,
        contract_type: OfferContractType {
            id: view.contract_type,
            label: view.contract_type_label,
        },
        start_date: view.start_date,
        currency: view.currency,
        base_salary_cents: view.base_salary_cents,
        salary_period: view.salary_period,
        sign_on_bonus_cents: view.sign_on_bonus_cents,
        variable_pay_target_cents: view.variable_pay_target_cents,
        additional_terms: view.additional_terms,
        letter_body: view.letter_body,
        rendered_letter: view.rendered_letter,
        letter_sha256: view.letter_sha256,
        pay_findings: view
            .pay_findings
            .into_iter()
            .map(|finding| OfferPayFinding {
                code: finding.code(),
                severity: finding.severity(),
            })
            .collect(),
        approvers: view.approvers.into_iter().map(approver).collect(),
        approvals_history: view.approvals_history.into_iter().map(approver).collect(),
        submitted_by: view.submitted_by,
        submitted_at: view.submitted_at.map(|at| at.to_string()),
        recipient: OfferRecipient {
            has_email: view.recipient.has_email,
            email: mask(PiiField::Email, view.recipient.email),
            tag: view.recipient.tag,
            changed_since_submission: view.recipient.changed_since_submission,
        },
        approved_at: view.approved_at.map(|at| at.to_string()),
        expires_in_days: view.expires_in_days,
        sent_at: view.sent_at.map(|at| at.to_string()),
        expires_at: view.expires_at.map(|at| at.to_string()),
        link_delivery: view.link_delivery.map(link_delivery),
        deliveries: view.deliveries.into_iter().map(delivery).collect(),
        answer: view.answer.map(|answer| OfferAnswer {
            status: answer.status,
            answered_at: answer.at.to_string(),
            signature_name: mask(PiiField::FullName, answer.signature_name),
            signed_at: (answer.status == OfferStatus::Accepted).then(|| answer.at.to_string()),
            decline_reason: answer.decline_reason,
            decline_note: answer.decline_note,
        }),
        created_by: created_by_body(creator),
        created_at: view.created_at.to_string(),
        updated_at: view.updated_at.to_string(),
    })
}

fn link_delivery(stored: dispatch::LinkDelivery) -> OfferLinkDelivery {
    match stored {
        dispatch::LinkDelivery::Email => OfferLinkDelivery::Email,
        dispatch::LinkDelivery::NoEmail => OfferLinkDelivery::NoEmail,
        dispatch::LinkDelivery::Phone => OfferLinkDelivery::Phone,
        dispatch::LinkDelivery::Shared => OfferLinkDelivery::Shared,
    }
}

/// A user's emails are never listed, so their kinds do not appear here.
fn delivery(stored: offers::Delivery) -> OfferDelivery {
    use dispatch::{EmailKind as Kind, EmailStatus as Status, SkipReason as Reason};
    OfferDelivery {
        kind: match stored.kind {
            Kind::OfferSent | Kind::ApprovalRequest | Kind::OfferAnswered => {
                OfferDeliveryKind::OfferSent
            }
            Kind::OfferAcceptedReceipt => OfferDeliveryKind::OfferAcceptedReceipt,
            Kind::OnboardingInvitation => OfferDeliveryKind::OnboardingInvitation,
            Kind::OnboardingReuploadRequested => OfferDeliveryKind::OnboardingReuploadRequested,
            Kind::OnboardingCompleted => OfferDeliveryKind::OnboardingCompleted,
            Kind::OnboardingDocumentAlert => OfferDeliveryKind::OnboardingDocumentAlert,
        },
        status: match stored.status {
            Status::Pending => OfferDeliveryStatus::Pending,
            Status::Sending => OfferDeliveryStatus::Sending,
            Status::Sent => OfferDeliveryStatus::Sent,
            Status::Skipped => OfferDeliveryStatus::Skipped,
            Status::Failed => OfferDeliveryStatus::Failed,
        },
        skip_reason: stored.skip_reason.map(|reason| match reason {
            Reason::NoEmail => OfferDeliverySkipReason::NoEmail,
            Reason::CandidateErased => OfferDeliverySkipReason::CandidateErased,
            Reason::LinkSuperseded => OfferDeliverySkipReason::LinkSuperseded,
            Reason::OfferWithdrawn => OfferDeliverySkipReason::OfferWithdrawn,
            Reason::RecipientInactive => OfferDeliverySkipReason::RecipientInactive,
            Reason::RecipientChanged => OfferDeliverySkipReason::RecipientChanged,
            Reason::SharedRecord => OfferDeliverySkipReason::SharedRecord,
            Reason::RecipientNoAccess => OfferDeliverySkipReason::RecipientNoAccess,
        }),
        at: stored.at.to_string(),
    }
}

/// An answer window the request gives must be 1 to 30 days.
fn expires_in_days(days: Option<u8>) -> Result<Option<u8>, ApiError> {
    match days {
        Some(days) if !(1..=30).contains(&days) => {
            Err(ApiError::Validation(vec![FieldError::new(
                "/expires_in_days",
                "Use 1 to 30 days.",
            )]))
        }
        days => Ok(days),
    }
}

macro_rules! dispatch_route {
    ($name:ident, $operation:ident, $path:literal, $id:literal, $description:literal) => {
        #[utoipa::path(
            post, path = $path, tag = "offers", operation_id = $id, description = $description,
            params(("business_unit_id" = String, Path, format = "uuid"), ("offer_id" = String, Path, format = "uuid")),
            request_body = SendOfferRequest,
            responses(
                (status = 200, description = "The offer, in sent_to_candidate.", body = Offer),
                (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
                (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
                (status = 403, description = "Forbidden or recipient-change-needs-user.", body = ProblemDetails, content_type = "application/problem+json"),
                (status = 404, description = "Outside the caller's scope.", body = ProblemDetails, content_type = "application/problem+json"),
                (status = 409, description = "offer-state-conflict or job-state-conflict.", body = ProblemDetails, content_type = "application/problem+json"),
                (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
                (status = 422, description = "Invalid fields.", body = ProblemDetails, content_type = "application/problem+json"),
                (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
            ),
        )]
        pub async fn $name(
            State(state): State<AppState>,
            request_id: Option<Extension<RequestId>>,
            scope: BusinessUnitScope,
            Path((_, raw_offer)): Path<(String, String)>,
            ApiJson(request): ApiJson<SendOfferRequest>,
        ) -> Result<Json<Offer>, ApiError> {
            let id = offer_id(&raw_offer)?;
            let unit = scope.business_unit.id;
            scope.ctx.require_in(unit, UnitPermission::OffersManage)?;
            let days = expires_in_days(request.expires_in_days)?;
            let emails = state.offer_emails().await?;
            let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
            let ctx = context(&state, &scope.ctx, unit, &request_id);
            offers::$operation(&mut tx, &ctx, id, days, emails)
                .await
                .map_err(|error| offer_error(error, state.lock_timeout))?;
            finish(tx, &state, &scope, id).await
        }
    };
}

dispatch_route!(
    send_offer,
    send,
    "/v1/business-units/{business_unit_id}/offers/{offer_id}/send",
    "sendOffer",
    "Send an approved offer to the candidate. Requires offers.manage."
);
dispatch_route!(
    resend_offer,
    resend,
    "/v1/business-units/{business_unit_id}/offers/{offer_id}/resend",
    "resendOffer",
    "Issue a new link and email it; every older link stops. Requires offers.manage."
);

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/offers/{offer_id}/share", tag = "offers",
    operation_id = "shareOffer",
    description = "Get a link to hand to the candidate; every older link stops. Requires offers.manage and a signed-in user: an API key is refused.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("offer_id" = String, Path, format = "uuid")),
    request_body = ShareOfferRequest,
    responses(
        (status = 200, description = "The link, shown once.", body = SharedOffer, headers(("Cache-Control" = String, description = "no-store"))),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Outside the caller's scope.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "offer-state-conflict or offer-contact-unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid fields.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn share_offer(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_offer)): Path<(String, String)>,
    ApiJson(request): ApiJson<ShareOfferRequest>,
) -> Result<Response, ApiError> {
    let id = offer_id(&raw_offer)?;
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::OffersManage)?;
    // A link signs the offer, so the person who hands it over is a named user (§7.16).
    let user = decider(&scope.ctx)?;
    let days = expires_in_days(request.expires_in_days)?;
    let origin = state
        .auth
        .public_origin
        .clone()
        .ok_or_else(|| ApiError::internal("PUBLIC_ORIGIN is not set"))?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let ctx = context(&state, &scope.ctx, unit, &request_id);
    if request.contact.is_some() {
        // No phone can carry an offer until the proof operations exist. Another unit's offer is
        // still not found.
        offers::ensure_shareable_candidate(&mut tx, &ctx, id)
            .await
            .map_err(|error| offer_error(error, state.lock_timeout))?;
        return Err(ApiError::OfferContactUnavailable);
    }
    let shared = offers::share(&mut tx, &ctx, id, user, days)
        .await
        .map_err(|error| offer_error(error, state.lock_timeout))?;
    let Json(offer) = finish(tx, &state, &scope, id).await?;
    // Only now, after the commit, is the token of the new version derived.
    let token = OfferLink {
        offer_id: shared.offer_id,
        link_version: shared.link_version,
    }
    .token(&state.offer_link_key);
    let url = format!("{}/offer/open#token={token}", origin.trim_end_matches('/'));
    Ok((
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(SharedOffer { offer, url }),
    )
        .into_response())
}

fn offer_error(error: OfferError, lock_timeout: std::time::Duration) -> ApiError {
    let fields = |issues: Vec<ats_core::jobs::drafts::JobIssue>| {
        issues
            .into_iter()
            .map(|issue| FieldError::with_code(issue.pointer, issue.code, issue.message))
            .collect()
    };
    match error {
        OfferError::Database(error) => crate::routes::team::database_error(error, lock_timeout),
        OfferError::NotFound => ApiError::NotFound,
        OfferError::Anonymized => ApiError::CandidateAnonymized,
        OfferError::Exists(id) => ApiError::OfferExists {
            offer_id: id.as_uuid(),
        },
        OfferError::State(status) => ApiError::OfferStateConflict {
            detail: state_detail(status),
        },
        OfferError::Rejected => ApiError::OfferStateConflict {
            detail: "The application is in a rejected stage.",
        },
        OfferError::JobState(status) => ApiError::JobTransitionConflict { status },
        OfferError::OpeningState(status) => ApiError::OpeningStateConflict { status },
        OfferError::OpeningHeld => ApiError::OfferHoldsOpening,
        OfferError::Invalid(issues) => ApiError::Validation(fields(issues)),
        OfferError::NotReady(issues) => ApiError::OfferNotReady(fields(issues)),
        OfferError::NotAnApprover => ApiError::NotAnApprover,
        OfferError::SelfApproval => ApiError::OfferSelfApproval,
        OfferError::RecipientChanged => ApiError::OfferRecipientChanged,
        OfferError::RecipientChangeNeedsUser => ApiError::RecipientChangeNeedsUser,
    }
}

fn state_detail(status: OfferStatus) -> &'static str {
    match status {
        OfferStatus::Draft => "The offer is a draft.",
        OfferStatus::PendingApprover => {
            "The offer is waiting for approval, or another operation changed it."
        }
        OfferStatus::Approved => "The offer is approved.",
        OfferStatus::SentToCandidate => "The offer was sent to the candidate.",
        OfferStatus::Accepted => "The offer was accepted.",
        OfferStatus::Declined => "The offer was declined.",
        OfferStatus::Withdrawn => "The offer was withdrawn.",
    }
}

fn offer_id(raw: &str) -> Result<JobOfferId, ApiError> {
    Uuid::parse_str(raw)
        .map(JobOfferId::from_uuid)
        .map_err(|_| ApiError::NotFound)
}

fn application_id(raw: &str) -> Result<ApplicationId, ApiError> {
    Uuid::parse_str(raw)
        .map(ApplicationId::from_uuid)
        .map_err(|_| ApiError::NotFound)
}

fn context<'a>(
    state: &'a AppState,
    ctx: &AuthContext,
    unit: BusinessUnitId,
    request_id: &Option<Extension<RequestId>>,
) -> Context<'a> {
    Context {
        unit,
        actor: ctx.created_by(),
        keys: &state.digest_keys,
        trace_id: TraceId::parse(trace_id(request_id)),
        now: state.clock.now(),
    }
}

/// Reads the offer in the write's own transaction, commits, and answers it.
async fn finish(
    mut tx: TenantTx,
    state: &AppState,
    scope: &BusinessUnitScope,
    id: JobOfferId,
) -> Result<Json<Offer>, ApiError> {
    let view = offers::view(&mut tx, &state.digest_keys, scope.business_unit.id, id)
        .await
        .map_err(|error| offer_error(error, state.lock_timeout))?;
    let body = body(state, &scope.ctx, view)?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(body))
}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/offers",
    tag = "offers", operation_id = "createOffer",
    description = "Create a draft offer. Requires offers.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    request_body = OfferFields,
    responses(
        (status = 201, description = "Created.", body = Offer),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Outside the caller's scope.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "offer-exists (with offer_id), job-state-conflict, or offer-state-conflict.", body = crate::pipeline_contract::OfferProblem, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid fields.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn create_offer(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_application)): Path<(String, String)>,
    ApiJson(request): ApiJson<OfferFields>,
) -> Result<(StatusCode, Json<Offer>), ApiError> {
    let application = application_id(&raw_application)?;
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::OffersManage)?;
    let input = request.input()?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let ctx = context(&state, &scope.ctx, unit, &request_id);
    let id = offers::create(&mut tx, &ctx, application, input)
        .await
        .map_err(|error| offer_error(error, state.lock_timeout))?;
    Ok((StatusCode::CREATED, finish(tx, &state, &scope, id).await?))
}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/offers",
    tag = "offers", operation_id = "listApplicationOffers",
    description = "The application's offers, newest first. Requires offers.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = OfferList),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Outside the caller's scope.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_application_offers(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_application)): Path<(String, String)>,
) -> Result<Json<OfferList>, ApiError> {
    let application = application_id(&raw_application)?;
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::OffersRead)?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let views = offers::views_for_application(&mut tx, &state.digest_keys, unit, application)
        .await
        .map_err(|error| offer_error(error, state.lock_timeout))?;
    tx.commit().await?;
    let items = views
        .into_iter()
        .map(|view| body(&state, &scope.ctx, view))
        .collect::<Result<_, _>>()?;
    Ok(Json(OfferList { items }))
}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/offers", tag = "offers",
    operation_id = "listOffers",
    description = "The unit's offers, most recently updated first. Requires offers.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), OfferFilters),
    responses(
        (status = 200, description = "Success.", body = OfferPage),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Outside the caller's scope.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_offers(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    filters: Result<Query<OfferFilters>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<OfferPage>, ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::OffersRead)?;
    let Query(filters) = filters.map_err(|_| ApiError::MalformedRequest)?;
    let job: Option<JobId> = filters.job_id.as_deref().map(job_id).transpose()?;
    let after = filters
        .cursor
        .as_deref()
        .map(|cursor| offers::parse_cursor(cursor).ok_or(ApiError::MalformedRequest))
        .transpose()?;
    let limit = filters.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ApiError::MalformedRequest);
    }
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let page = offers::list(
        &mut tx,
        &state.digest_keys,
        unit,
        filters.status,
        job,
        after,
        limit as usize,
    )
    .await
    .map_err(|error| offer_error(error, state.lock_timeout))?;
    tx.commit().await?;
    page_body(&state, &scope.ctx, page)
}

fn page_body(
    state: &AppState,
    ctx: &AuthContext,
    page: offers::OfferPage,
) -> Result<Json<OfferPage>, ApiError> {
    Ok(Json(OfferPage {
        items: page
            .items
            .into_iter()
            .map(|view| body(state, ctx, view))
            .collect::<Result<_, _>>()?,
        next_cursor: page.next_cursor,
    }))
}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/offers/{offer_id}", tag = "offers",
    operation_id = "getOffer",
    description = "One offer. Requires offers.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("offer_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = Offer),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Outside the caller's scope.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_offer(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_offer)): Path<(String, String)>,
) -> Result<Json<Offer>, ApiError> {
    let id = offer_id(&raw_offer)?;
    scope
        .ctx
        .require_in(scope.business_unit.id, UnitPermission::OffersRead)?;
    let tx = scope.ctx.tenant_read_snapshot().await?;
    finish(tx, &state, &scope, id).await
}

#[utoipa::path(
    patch, path = "/v1/business-units/{business_unit_id}/offers/{offer_id}", tag = "offers",
    operation_id = "updateOffer",
    description = "Edit a draft offer. Requires offers.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("offer_id" = String, Path, format = "uuid")),
    request_body = OfferFields,
    responses(
        (status = 200, description = "Success.", body = Offer),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Outside the caller's scope.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "offer-state-conflict or job-state-conflict.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid fields.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn update_offer(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_offer)): Path<(String, String)>,
    ApiJson(request): ApiJson<OfferFields>,
) -> Result<Json<Offer>, ApiError> {
    let id = offer_id(&raw_offer)?;
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::OffersManage)?;
    let input = request.input()?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let ctx = context(&state, &scope.ctx, unit, &request_id);
    offers::update(&mut tx, &ctx, id, input)
        .await
        .map_err(|error| offer_error(error, state.lock_timeout))?;
    finish(tx, &state, &scope, id).await
}

macro_rules! transition_route {
    ($name:ident, $operation:ident, $path:literal, $id:literal, $description:literal $(, $queue:ident)?) => {
        #[utoipa::path(
            post, path = $path, tag = "offers", operation_id = $id, description = $description,
            params(("business_unit_id" = String, Path, format = "uuid"), ("offer_id" = String, Path, format = "uuid")),
            responses(
                (status = 200, description = "Success.", body = Offer),
                (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
                (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
                (status = 404, description = "Outside the caller's scope.", body = ProblemDetails, content_type = "application/problem+json"),
                (status = 409, description = "offer-state-conflict or job-state-conflict.", body = ProblemDetails, content_type = "application/problem+json"),
                (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
                (status = 422, description = "offer-not-ready.", body = ProblemDetails, content_type = "application/problem+json"),
                (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
            ),
        )]
        pub async fn $name(
            State(state): State<AppState>,
            request_id: Option<Extension<RequestId>>,
            scope: BusinessUnitScope,
            Path((_, raw_offer)): Path<(String, String)>,
        ) -> Result<Json<Offer>, ApiError> {
            let id = offer_id(&raw_offer)?;
            let unit = scope.business_unit.id;
            scope.ctx.require_in(unit, UnitPermission::OffersManage)?;
            // Built before the request takes its connection: building it needs one.
            $(state.$queue().await?;)?
            let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
            let ctx = context(&state, &scope.ctx, unit, &request_id);
            offers::$operation(&mut tx, &ctx, id $(, state.$queue().await?)?)
                .await
                .map_err(|error| offer_error(error, state.lock_timeout))?;
            finish(tx, &state, &scope, id).await
        }
    };
}

transition_route!(
    submit_offer,
    submit,
    "/v1/business-units/{business_unit_id}/offers/{offer_id}/submit",
    "submitOffer",
    "Submit a draft for approval. Requires offers.manage.",
    offer_emails
);
transition_route!(
    recall_offer,
    recall,
    "/v1/business-units/{business_unit_id}/offers/{offer_id}/recall",
    "recallOffer",
    "Take a pending offer back to draft. Requires offers.manage."
);
transition_route!(
    reopen_offer,
    reopen,
    "/v1/business-units/{business_unit_id}/offers/{offer_id}/reopen",
    "reopenOffer",
    "Take an approved offer back to draft. Requires offers.manage."
);
transition_route!(
    withdraw_offer,
    withdraw,
    "/v1/business-units/{business_unit_id}/offers/{offer_id}/withdraw",
    "withdrawOffer",
    "Withdraw a live offer. Requires offers.manage."
);

/// The user who approves or rejects. One who holds no `offers.approve` in the unit now is not an
/// approver of anything there (spec §7.3).
fn approver(scope: &BusinessUnitScope) -> Result<UserId, ApiError> {
    let user = decider(&scope.ctx)?;
    scope
        .ctx
        .require_in(scope.business_unit.id, UnitPermission::OffersApprove)
        .map_err(|_| ApiError::NotAnApprover)?;
    Ok(user)
}

/// The signed-in user who decides. An API key never does: a person always signs off.
fn decider(ctx: &AuthContext) -> Result<UserId, ApiError> {
    match ctx.principal {
        Principal::User { user_id, .. } => Ok(user_id),
        Principal::ApiKey { .. } => Err(ApiError::Forbidden),
    }
}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/offers/{offer_id}/approve", tag = "offers",
    operation_id = "approveOffer",
    description = "Approve a submitted revision. A pending approver who holds offers.approve.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("offer_id" = String, Path, format = "uuid")),
    request_body = OfferApprovalRequest,
    responses(
        (status = 200, description = "Success.", body = Offer),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "not-an-approver or self-approval-not-allowed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Outside the caller's scope.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "offer-state-conflict or offer-recipient-changed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid comment.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn approve_offer(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_offer)): Path<(String, String)>,
    ApiJson(request): ApiJson<OfferApprovalRequest>,
) -> Result<Json<Offer>, ApiError> {
    let id = offer_id(&raw_offer)?;
    let unit = scope.business_unit.id;
    let approver = approver(&scope)?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let ctx = context(&state, &scope.ctx, unit, &request_id);
    let decision = Decision {
        revision: request.revision,
        recipient_tag: Some(request.recipient_tag),
        comment: request.comment,
    };
    offers::approve(&mut tx, &ctx, id, approver, decision)
        .await
        .map_err(|error| offer_error(error, state.lock_timeout))?;
    finish(tx, &state, &scope, id).await
}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/offers/{offer_id}/reject", tag = "offers",
    operation_id = "rejectOffer",
    description = "Send a submitted offer back to draft. A pending approver who holds offers.approve.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("offer_id" = String, Path, format = "uuid")),
    request_body = OfferRejectionRequest,
    responses(
        (status = 200, description = "Success.", body = Offer),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "not-an-approver.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Outside the caller's scope.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "offer-state-conflict.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "A comment is required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn reject_offer(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_offer)): Path<(String, String)>,
    ApiJson(request): ApiJson<OfferRejectionRequest>,
) -> Result<Json<Offer>, ApiError> {
    let id = offer_id(&raw_offer)?;
    let unit = scope.business_unit.id;
    let approver = approver(&scope)?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let ctx = context(&state, &scope.ctx, unit, &request_id);
    let decision = Decision {
        revision: request.revision,
        recipient_tag: None,
        comment: request.comment,
    };
    offers::reject(&mut tx, &ctx, id, approver, decision)
        .await
        .map_err(|error| offer_error(error, state.lock_timeout))?;
    finish(tx, &state, &scope, id).await
}

#[utoipa::path(
    get, path = "/v1/me/offer-approvals", tag = "offers", operation_id = "listMyOfferApprovals",
    description = "Offers waiting for the signed-in user's decision, in units where they hold offers.approve now.",
    params(MyOfferApprovalFilters),
    responses(
        (status = 200, description = "Success.", body = OfferPage),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_my_offer_approvals(
    State(state): State<AppState>,
    ctx: AuthContext,
    filters: Result<Query<MyOfferApprovalFilters>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<OfferPage>, ApiError> {
    let user = decider(&ctx)?;
    let Query(filters) = filters.map_err(|_| ApiError::MalformedRequest)?;
    let after = filters
        .cursor
        .as_deref()
        .map(|cursor| offers::parse_cursor(cursor).ok_or(ApiError::MalformedRequest))
        .transpose()?;
    let mut tx = ctx.tenant_read_snapshot().await?;
    // The permissions of this request: a lowered role or a removed membership hides the offer,
    // and an archived unit is listed only for a caller who manages units (ADR 0003 §1).
    let units = repo::business_units::list(
        &mut tx,
        &ctx.visible_business_units(),
        ctx.permissions().has(OrgPermission::BusinessUnitsManage),
    )
    .await?
    .into_iter()
    .map(|unit| unit.id)
    .filter(|&unit| ctx.require_in(unit, UnitPermission::OffersApprove).is_ok())
    .collect();
    let page = offers::pending_for(
        &mut tx,
        &state.digest_keys,
        user,
        Some(units),
        after,
        DEFAULT_LIMIT as usize,
    )
    .await
    .map_err(|error| offer_error(error, state.lock_timeout))?;
    tx.commit().await?;
    page_body(&state, &ctx, page)
}
