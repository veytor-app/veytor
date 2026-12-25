//! Sending a recovery code to a candidate's phone (ADR 0010 section 5, **Recovery lane**). The
//! identity check is part of the send: a statement recorded earlier never authorizes one.

use std::sync::Arc;

use ats_core::auth::permissions::OrgPermission;
use ats_core::identity::recovery::{self, RecoveryError, RecoverySend};
use ats_core::identity::send::{Sender, deliver};
use ats_core::ids::CandidateId;
use ats_core::privacy::audit::{ReceivedVia, TraceId};
use ats_core::repo;
use axum::Extension;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::Deserialize;
use utoipa::ToSchema;

use crate::app::AppState;
use crate::auth::scope::BusinessUnitScope;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::portal::public_origin;
use crate::routes::team::{database_error, path_id};

/// The identity statement of the user who checked the person and their phone.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SendRecoveryCode {
    /// `in_person`, `phone_call`, `letter`, or `other`.
    #[schema(example = "phone_call")]
    received_via: String,
    /// The day the person was checked, from the candidate's creation through today.
    #[schema(format = "date")]
    received_on: String,
    /// Must be `true`: the user checked the person's identity.
    identity_checked: bool,
    /// Must be `true`: the user checked that the person holds the candidate's current phone.
    phone_checked: bool,
    /// The `phone_revision` the user saw on the candidate page.
    phone_revision: i32,
}

fn invalid(pointer: &str, code: &str, message: &str) -> ApiError {
    ApiError::Validation(vec![FieldError::with_code(pointer, code, message)])
}

/// Send a recovery code to a candidate's phone, so the candidate can sign in again.
///
/// Requires `privacy.manage`. The request is the identity check: the user states that they checked
/// the person and that the person holds the candidate's current phone, and names the
/// `phone_revision` they saw. A revision that is no longer current answers
/// `409 candidate.phone_changed` and nothing is recorded or sent. Otherwise the phone is enrolled,
/// a code is created, and a message with the code and a link to the recovery page is sent after
/// the response. The candidate's earlier recovery codes end only when this one is recorded as
/// sent. It spends the recovery lane only. To exercise a right instead, record a request.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/recovery-code",
    tag = "candidates",
    operation_id = "sendCandidateRecoveryCode",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("candidate_id" = String, Path, format = "uuid", description = "The candidate's ID."),
    ),
    request_body = SendRecoveryCode,
    responses(
        (status = 202, description = "Accepted: the code is queued for delivery."),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "The caller lacks privacy.manage or failed the origin check.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "No such candidate in the business unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Phone Changed (`candidate.phone_changed`): `phone_revision` is no longer the candidate's; or Recovery Unavailable (`recovery-unavailable`): today's recovery allowance or the number's 3 recovery messages of the day are spent. Nothing was recorded.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "The candidate was anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "The candidate holds no phone, a statement is missing, or a date or delivery method is invalid.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate Limited: the user sent 20 recovery codes in the last hour.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: a lock timeout rolled back the write and provides Retry-After. Outcome Unknown (`outcome-unknown`): the commit could have succeeded. Check the current state before retrying.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn send_candidate_recovery_code(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    ApiJson(request): ApiJson<SendRecoveryCode>,
) -> Result<StatusCode, ApiError> {
    let id = CandidateId::from_uuid(path_id(&raw_id)?);
    let unit = scope.business_unit.id;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let write_error = |error| database_error(error, state.lock_timeout);
    repo::candidates::get(&mut tx, unit, id)
        .await
        .map_err(write_error)?
        .ok_or(ApiError::NotFound)?;
    scope.ctx.require(OrgPermission::PrivacyManage)?;
    let user = scope.ctx.user_id().ok_or(ApiError::Forbidden)?;
    let candidate = repo::candidates::get_for_update(&mut tx, unit, id)
        .await
        .map_err(write_error)?
        .ok_or(ApiError::NotFound)?;
    if candidate.is_anonymized() {
        return Err(ApiError::CandidateAnonymized);
    }
    let via = ReceivedVia::parse(&request.received_via).ok_or_else(|| {
        invalid(
            "/received_via",
            "received_via.invalid",
            "Select how the person was checked.",
        )
    })?;
    if !request.identity_checked {
        return Err(invalid(
            "/identity_checked",
            "identity_checked.required",
            "State that you checked the person's identity.",
        ));
    }
    if !request.phone_checked {
        return Err(invalid(
            "/phone_checked",
            "phone_checked.required",
            "State that you checked that the person holds this phone.",
        ));
    }
    let now = state.clock.now();
    let utc = jiff::tz::TimeZone::UTC;
    let received_on = request
        .received_on
        .parse::<jiff::civil::Date>()
        .ok()
        .filter(|date| candidate.created_at.to_zoned(utc.clone()).date() <= *date)
        .filter(|date| *date <= now.to_zoned(utc.clone()).date())
        .ok_or_else(|| {
            invalid(
                "/received_on",
                "received_on.out_of_range",
                "Use a date from candidate creation through today.",
            )
        })?;
    let challenge = recovery::send_recovery(
        &mut tx,
        &candidate,
        &RecoverySend {
            keys: &state.digest_keys,
            unit,
            user,
            seen_revision: request.phone_revision,
            received_via: via,
            received_on,
            locale: candidate.locale,
            trace_id: TraceId::parse(trace_id(&request_id)),
            now,
        },
    )
    .await
    .map_err(|error| match error {
        RecoveryError::NoPhone => invalid(
            "/phone_revision",
            "phone.missing",
            "The candidate holds no phone to send a code to.",
        ),
        RecoveryError::PhoneChanged => ApiError::PhoneChanged,
        RecoveryError::Unavailable => ApiError::RecoveryUnavailable,
        RecoveryError::RateLimited => ApiError::RateLimited {
            retry_after: std::time::Duration::from_secs(600),
        },
        RecoveryError::Database(error) => write_error(error),
    })?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    spawn_delivery(&state, challenge, trace_id(&request_id).to_owned());
    Ok(StatusCode::ACCEPTED)
}

fn spawn_delivery(state: &AppState, challenge_id: uuid::Uuid, trace: String) {
    let pool = state.pool.clone();
    let keys = state.digest_keys.clone();
    let channel = Arc::clone(&state.extensions.code_channel);
    let clock = Arc::clone(&state.clock);
    let origin = public_origin(state).to_owned();
    state.background.spawn_delivery(async move {
        let submissions = ats_core::identity::delivery::NoSubmissions;
        let sender = Sender {
            keys: &keys,
            channel: channel.as_ref(),
            clock: clock.as_ref(),
            origin: &origin,
            submissions: &submissions,
        };
        let outcome = deliver(&pool, &sender, challenge_id).await;
        match &outcome {
            Ok(delivered) => tracing::info!(
                event = "portal.recovery_code.delivery",
                outcome = ?delivered,
                trace_id = trace,
                "security event"
            ),
            Err(err) => tracing::error!(
                event = "portal.recovery_code.delivery",
                outcome = "database_error",
                error = %err,
                trace_id = trace,
                "security event"
            ),
        }
        matches!(
            outcome,
            Ok(ats_core::identity::send::Delivered::Sent
                | ats_core::identity::send::Delivered::NotSent)
        )
    });
}
