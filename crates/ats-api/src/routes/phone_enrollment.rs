//! Enrolling a candidate's phone by a staff identity check (ADR 0010 section 5 and 7; consent
//! spec §7.11). A number that a user typed is not the candidate's until a user with
//! `privacy.manage` states that they checked the person and the phone.

use ats_core::auth::permissions::OrgPermission;
use ats_core::identity::enroll::{self, EnrollError};
use ats_core::ids::CandidateId;
use ats_core::privacy::audit::{ReceivedVia, TraceId};
use ats_core::repo;
use axum::extract::{Path, State};
use axum::{Extension, Json};
use serde::Deserialize;
use utoipa::ToSchema;

use crate::app::AppState;
use crate::auth::scope::BusinessUnitScope;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::candidates::{CandidateBody, consent_summaries, summary_of};
use crate::routes::team::{database_error, path_id};

/// The identity statement of a user who checked the person and their phone.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EnrollPhone {
    /// `in_person`, `phone_call`, `letter`, or `other`.
    #[schema(example = "in_person")]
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

/// Enroll a candidate's phone.
///
/// Requires `privacy.manage`. The user states that they checked the person's identity and that the
/// person holds the candidate's current phone, and names the `phone_revision` they saw: a revision
/// that is no longer current answers `409 candidate.phone_changed` and records nothing. Otherwise
/// the phone is enrolled, which lets a phone session opened after this point grant consent (a
/// session opened before never does). The statement is recorded in the audit trail by user and
/// `received_via`, never as text and never with the number.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/phone-enrollment",
    tag = "candidates",
    operation_id = "enrollCandidatePhone",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("candidate_id" = String, Path, format = "uuid", description = "The candidate's ID."),
    ),
    request_body = EnrollPhone,
    responses(
        (status = 200, description = "The candidate, with the phone enrolled.", body = CandidateBody),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "The caller lacks privacy.manage or failed the origin check.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "No such candidate in the business unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Phone Changed: `phone_revision` is no longer the candidate's. Nothing was recorded.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "The candidate was anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "The candidate holds no phone, a statement is missing, or a date or delivery method is invalid.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: a lock timeout rolled back the write and provides Retry-After. Outcome Unknown (`outcome-unknown`): the commit could have succeeded. Check the current state before retrying.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn enroll_candidate_phone(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    ApiJson(request): ApiJson<EnrollPhone>,
) -> Result<Json<CandidateBody>, ApiError> {
    let id = CandidateId::from_uuid(path_id(&raw_id)?);
    let unit = scope.business_unit.id;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let write_error = |error| database_error(error, state.lock_timeout);
    // A missing candidate is a unit-scoped 404 before the permission is checked. This read takes
    // no row lock.
    repo::candidates::get(&mut tx, unit, id)
        .await
        .map_err(write_error)?
        .ok_or(ApiError::NotFound)?;
    scope.ctx.require(OrgPermission::PrivacyManage)?;
    // `privacy.manage` is users-only, so a key never reaches this line.
    scope.ctx.user_id().ok_or(ApiError::Forbidden)?;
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
    enroll::enroll_phone(
        &mut tx,
        &state.digest_keys,
        unit,
        &candidate,
        request.phone_revision,
        via,
        Some(received_on),
        scope.ctx.actor(),
        TraceId::parse(trace_id(&request_id)),
        now,
    )
    .await
    .map_err(|error| match error {
        EnrollError::NoPhone => invalid(
            "/phone_revision",
            "phone.missing",
            "The candidate holds no phone to enroll.",
        ),
        EnrollError::PhoneChanged => ApiError::PhoneChanged,
        EnrollError::Database(error) => write_error(error),
    })?;
    // Read it again, so the answer carries the enrollment.
    let candidate = repo::candidates::get(&mut tx, unit, id)
        .await
        .map_err(write_error)?
        .ok_or(ApiError::NotFound)?;
    let summaries =
        consent_summaries(&mut tx, &scope, std::slice::from_ref(&candidate), now).await?;
    let resumes = crate::routes::resumes::candidate_summaries(
        &mut tx,
        &state,
        unit,
        std::slice::from_ref(&candidate),
    )
    .await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(crate::routes::candidates::body(
        &scope,
        &state,
        candidate,
        summary_of(&summaries, id),
        &resumes,
    )))
}
