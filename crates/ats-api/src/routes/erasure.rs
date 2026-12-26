//! Right-to-erasure anonymization from the portal and by staff (consent and privacy spec §7.6).

use ats_core::auth::permissions::OrgPermission;
use ats_core::ids::CandidateId;
use ats_core::portal::PortalAccess;
use ats_core::privacy::audit::TraceId;
use ats_core::privacy::erasure::UNCONFIRMED_PHONE_NOTICE;
use ats_core::privacy::erasure::{ErasureReceipt, Requester};
use ats_core::privacy::registry::{CandidateRef, PrivacyError};
use ats_core::repo;
use axum::extract::{Path, State};
use axum::{Extension, Json};
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::portal::PortalSession;
use crate::auth::scope::BusinessUnitScope;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::team::path_id;

/// How recent a portal sign-in must be to erase (spec §4, decision P9).
pub(crate) const RECENT_SIGN_IN: SignedDuration = SignedDuration::from_mins(15);

/// The confirmation every erasure needs: erasure cannot be undone.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ErasureRequest {
    /// Must be `true`.
    pub confirm: bool,
}

/// The candidate confirms erasure using the reference of the overview they saw.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PortalErasureRequest {
    /// Must be `true`.
    pub confirm: bool,
    /// Reference from the displayed overview; required after session authentication.
    #[serde(
        default,
        deserialize_with = "crate::auth::portal::deserialize_session_reference"
    )]
    #[schema(value_type = String, required = true, min_length = 1)]
    pub session_reference: Option<String>,
}

/// Whether the erasure happened or waits for the end of a legal hold.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErasureStatusBody {
    Completed,
    Scheduled,
}

/// The erasure receipt. Erasing again returns the same receipt.
#[derive(Debug, Serialize, ToSchema)]
pub struct ErasureBody {
    /// The erasure request in the privacy request register.
    #[schema(value_type = String, format = "uuid")]
    pub request_id: Uuid,
    pub status: ErasureStatusBody,
    /// When the personal data was erased; absent while the erasure is scheduled.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(format = "date-time")]
    pub erased_at: Option<String>,
    /// When a scheduled erasure runs: the end of the legal hold. Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(format = "date-time")]
    pub execute_after: Option<String>,
    /// What this erasure does not reach. The same sentence whatever the data.
    pub notice: &'static str,
}

impl From<ErasureReceipt> for ErasureBody {
    fn from(receipt: ErasureReceipt) -> Self {
        Self {
            request_id: receipt.request_id,
            status: match receipt.status {
                ats_core::privacy::erasure::ErasureStatus::Completed => {
                    ErasureStatusBody::Completed
                }
                ats_core::privacy::erasure::ErasureStatus::Scheduled => {
                    ErasureStatusBody::Scheduled
                }
            },
            erased_at: receipt.erased_at.map(|at| at.to_string()),
            execute_after: receipt
                .execute_after
                .filter(|_| receipt.erased_at.is_none())
                .map(|at| at.to_string()),
            notice: UNCONFIRMED_PHONE_NOTICE,
        }
    }
}

pub(crate) fn confirmed(confirm: bool) -> Result<(), ApiError> {
    if confirm {
        return Ok(());
    }
    Err(ApiError::Validation(vec![FieldError::with_code(
        "/confirm",
        "confirm.required",
        "Confirm the erasure: it cannot be undone.",
    )]))
}

/// Erase the signed-in candidate's personal data.
///
/// Needs a portal session opened in the last 15 minutes (`403 recent-sign-in-required`
/// otherwise) and `Origin` equal to the public origin. Without a legal hold, the candidate's
/// personal data is erased at once and the receipt says `completed`; the portal session ends with
/// it. Under a legal hold (the US one-year record hold), every consent is withdrawn at once and
/// the erasure is `scheduled` for the end of the hold. Erasing again returns the same receipt.
#[utoipa::path(
    post,
    path = "/v1/portal/erasure",
    tag = "portal",
    operation_id = "erasePortalCandidate",
    request_body = PortalErasureRequest,
    responses(
        (status = 200, description = "The erasure receipt.", body = ErasureBody),
        (status = 401, description = "Unauthenticated: no portal session, or it expired or ended; or the request carries an `Authorization` header.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Identity Check Required: the session was opened by a phone code, which never erases directly. Recent Sign-In Required: the portal session was opened more than 15 minutes ago; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Portal Session Changed: the reference belongs to a different session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: `session_reference` is missing or empty, `confirm` is missing or not `true` (`confirm.required`), or a field is unknown.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable. For `service-unavailable` the candidate's record stayed locked by another change, or too many portal requests are in progress: nothing was done; retry the request. For `outcome-unknown` the connection was lost while saving: the erasure may have been recorded. Do not resubmit blindly: retry once; `401` then means the erasure was recorded (the candidate is anonymized and the session ended) or the session expired, and a repeated request never records a second erasure or audit entry.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn portal_erasure(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    session: PortalSession,
    ApiJson(request): ApiJson<PortalErasureRequest>,
) -> Result<Json<ErasureBody>, ApiError> {
    let ctx = session.admit(&state).await?;
    ctx.require_link_session()?;
    state.erasure.prepare().await.map_err(ApiError::from)?;
    let mut tx = ctx.tenant_tx(PortalAccess::Write).await?;
    let now = state.clock.now();
    let principal = &ctx.principal;
    if principal
        .created_at
        .checked_add(RECENT_SIGN_IN)
        .is_ok_and(|recent_until| recent_until < now)
    {
        return Err(ApiError::RecentSignInRequired);
    }
    ctx.check_session_reference(request.session_reference.as_deref())?;
    confirmed(request.confirm)?;
    let receipt = state
        .erasure
        .erase(
            &mut tx,
            &CandidateRef {
                business_unit_id: principal.business_unit_id,
                candidate_id: principal.candidate_id,
                at: now,
            },
            Requester::Candidate {
                session_id: principal.session_id,
                evidence_message_id: principal.evidence_message_id.clone(),
            },
            TraceId::parse(trace_id(&request_id)),
        )
        .await
        .map_err(|error| match error {
            PrivacyError::NotFound | PrivacyError::Anonymized => ApiError::Unauthenticated,
            PrivacyError::IdentityCheckPending => ApiError::Conflict {
                detail: "The request waits for an identity check.",
            },
            PrivacyError::Database(error) => error.into(),
        })?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    tracing::info!(
        event = "privacy.erasure",
        status = receipt.status.as_str(),
        requested_by = "candidate",
        organization_id = %principal.organization_id(),
        candidate_id = %principal.candidate_id,
        request_id = %receipt.request_id,
        trace_id = trace_id(&request_id),
        "erasure recorded"
    );
    Ok(Json(receipt.into()))
}

/// Erase a candidate's personal data.
///
/// Needs `privacy.manage`, which only owner and admin users hold: no API key can erase. Without
/// a legal hold, the candidate's personal data is erased at once (`completed`); under one, every
/// consent is withdrawn at once and the erasure is `scheduled` for the end of the hold. Erasing
/// again returns the same receipt. The candidate row stays, without personal data, so counts do
/// not change.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/erasure",
    tag = "privacy",
    operation_id = "eraseCandidate",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("candidate_id" = String, Path, format = "uuid", description = "The candidate's ID."),
    ),
    request_body = ErasureRequest,
    responses(
        (status = 200, description = "The erasure receipt.", body = ErasureBody),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `privacy.manage` (every API key does); or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit or candidate in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate Anonymized: the candidate's personal data was erased without an erasure request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: `confirm` is missing or not `true` (`confirm.required`), or a field is unknown.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: a lock timeout rolled back the write and provides Retry-After. Outcome Unknown (`outcome-unknown`): the commit could have succeeded. Check the current state before retrying.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn staff_erasure(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    ApiJson(request): ApiJson<ErasureRequest>,
) -> Result<Json<ErasureBody>, ApiError> {
    let candidate_id = CandidateId::from_uuid(path_id(&raw_id)?);
    let unit = scope.business_unit.id;
    state.erasure.prepare().await.map_err(ApiError::from)?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    repo::candidates::get(&mut tx, unit, candidate_id)
        .await?
        .ok_or(ApiError::NotFound)?;
    scope.ctx.require(OrgPermission::PrivacyManage)?;
    confirmed(request.confirm)?;
    // `privacy.manage` is users-only, so a key never reaches this line.
    let user_id = scope.ctx.user_id().ok_or(ApiError::Forbidden)?;
    let receipt = state
        .erasure
        .erase(
            &mut tx,
            &CandidateRef {
                business_unit_id: unit,
                candidate_id,
                at: state.clock.now(),
            },
            Requester::Staff(user_id),
            TraceId::parse(trace_id(&request_id)),
        )
        .await
        .map_err(|error| match error {
            PrivacyError::NotFound => ApiError::NotFound,
            PrivacyError::Anonymized => ApiError::CandidateAnonymized,
            PrivacyError::IdentityCheckPending => ApiError::Conflict {
                detail: "Record the identity check of the waiting request first.",
            },
            PrivacyError::Database(error) => {
                crate::routes::team::database_error(error, state.lock_timeout)
            }
        })?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    tracing::info!(
        event = "privacy.erasure",
        status = receipt.status.as_str(),
        requested_by = "staff",
        organization_id = %scope.ctx.organization_id,
        candidate_id = %candidate_id,
        request_id = %receipt.request_id,
        trace_id = trace_id(&request_id),
        "erasure recorded"
    );
    Ok(Json(receipt.into()))
}
