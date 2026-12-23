//! Staff erasure of unconfirmed submissions by email (career-site-and-fast-apply §5.7;
//! ADR 0014 A1 and A5).

use std::sync::Arc;

use ats_core::auth::permissions::OrgPermission;
use ats_core::candidates::identity::normalize_email;
use ats_core::fast_apply::staff_erasure::{self, StaffErasure, StaffErasureError};
use ats_core::privacy::audit::TraceId;
use axum::Extension;
use axum::extract::State;
use axum::response::IntoResponse;

use crate::app::AppState;
use crate::auth::AuthContext;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::fast_apply_contract::{SubmissionErasureRequest, SubmissionErasureResult};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::privacy_requests::no_store;

/// Delete the unconfirmed submissions a person sent under an email, in every unit.
///
/// Phone submissions are not selected: a number can be shared, so they expire on their own.
#[utoipa::path(
    post, path = "/v1/privacy/application-submission-erasures", tag = "privacy",
    operation_id = "eraseApplicationSubmissions",
    request_body = SubmissionErasureRequest,
    responses(
        (status = 200, description = "How many submissions were deleted.", body = SubmissionErasureResult),
        (status = 401, description = "A staff session is required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Requires a user with organization-wide privacy.manage.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable: too many erasures are in progress.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn erase_application_submissions(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
    ApiJson(input): ApiJson<SubmissionErasureRequest>,
) -> Result<impl IntoResponse, ApiError> {
    ctx.require_user_session()?;
    ctx.require(OrgPermission::PrivacyManage)?;
    let session = ctx.session().ok_or(ApiError::Forbidden)?.clone();
    let mut errors = Vec::new();
    let email = normalize_email(&input.email);
    if email.is_none() {
        errors.push(FieldError::new("/email", "Enter a valid email address."));
    }
    if !input.identity_checked {
        errors.push(FieldError::new(
            "/identity_checked",
            "Confirm that you checked the person's identity.",
        ));
    }
    let (Some(email), true) = (email, errors.is_empty()) else {
        return Err(ApiError::Validation(errors));
    };
    let permit = state
        .erasure_admission
        .try_acquire(session.organization_id())
        .ok_or_else(|| ApiError::service_unavailable("too many erasures are in progress"))?;
    let trace = TraceId::parse(trace_id(&request_id));
    let (pool, keys, clock) = (
        state.pool.clone(),
        state.digest_keys.clone(),
        Arc::clone(&state.clock),
    );
    // The task owns the permit and the transaction, so a dropped request releases neither early.
    let deleted = tokio::spawn(async move {
        let _permit = permit;
        let request = StaffErasure {
            session: &session,
            email: &email,
            trace_id: trace,
        };
        staff_erasure::erase(&pool, &keys, clock.as_ref(), request).await
    })
    .await
    .map_err(|_| ApiError::service_unavailable("the erasure did not finish"))?
    .map_err(|error| match error {
        StaffErasureError::Unauthenticated => ApiError::Unauthenticated,
        StaffErasureError::Forbidden => ApiError::Forbidden,
        StaffErasureError::Db(error) => error.into(),
    })?;
    Ok(no_store(SubmissionErasureResult { deleted }))
}
