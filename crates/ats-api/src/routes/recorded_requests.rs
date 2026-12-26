//! Requests staff record and requests that wait for an identity check (consent and privacy spec
//! §7.5, §7.11; ADR 0010 section 5 and 7).

use ats_core::auth::permissions::OrgPermission;
use ats_core::country_packs::Purpose;
use ats_core::identity::enroll::{self, EnrollError};
use ats_core::ids::{AiAuditEntryId, CandidateId};
use ats_core::portal::PortalAccess;
use ats_core::privacy::ExportAudience;
use ats_core::privacy::audit::{Actor, AuditEvent, ReceivedVia, TraceId};
use ats_core::privacy::erasure::Requester;
use ats_core::privacy::export::{self, Caller, ExportFor};
use ats_core::privacy::registry::{CandidateRef, PrivacyError};
use ats_core::privacy::requests::{
    self, IdentityConfirmedVia, Intake, PrivacyRequest, RequestKind, RequestStatus, RequestedBy,
};
use ats_core::repo::privacy_requests::{self as store, Release};
use ats_core::repo::{self};
use ats_core::resumes::hooks::Hooks;
use ats_core::storage::ConfiguredStore;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use jiff::Timestamp;
use serde::Deserialize;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::portal::PortalSession;
use crate::auth::scope::BusinessUnitScope;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::candidate_exports::{
    CandidateExport, ExportSessionContext, ExportStream, attachment, export_context,
    portal_export_error,
};
use crate::routes::erasure::{ErasureBody, RECENT_SIGN_IN, confirmed};
use crate::routes::portal::ConsentStateBody;
use crate::routes::privacy_requests::{RequestEntry, no_store, validate_text};
use crate::routes::team::{database_error, path_id};

fn invalid(pointer: &str, code: &str, message: &str) -> ApiError {
    ApiError::Validation(vec![FieldError::with_code(pointer, code, message)])
}

fn require_identity_statement(checked: bool) -> Result<(), ApiError> {
    if checked {
        return Ok(());
    }
    Err(invalid(
        "/identity_checked",
        "identity_checked.required",
        "State that you checked the person's identity.",
    ))
}

/// The date a user states a request arrived, no earlier than the candidate and no later than
/// today. Its deadline counts from the start of that day, in UTC.
fn received_on(raw: &str, created: Timestamp, now: Timestamp) -> Result<Timestamp, ApiError> {
    let utc = jiff::tz::TimeZone::UTC;
    raw.parse::<jiff::civil::Date>()
        .ok()
        .filter(|date| created.to_zoned(utc.clone()).date() <= *date)
        .filter(|date| *date <= now.to_zoned(utc.clone()).date())
        .and_then(|date| date.to_zoned(utc).ok())
        .map(|zoned| zoned.timestamp())
        .ok_or_else(|| {
            invalid(
                "/received_on",
                "received_on.out_of_range",
                "Use a date from candidate creation through today.",
            )
        })
}

fn enroll_error(error: EnrollError, state: &AppState) -> ApiError {
    match error {
        EnrollError::NoPhone => invalid(
            "/phone_revision",
            "phone.missing",
            "The candidate holds no phone to enroll.",
        ),
        EnrollError::PhoneChanged => ApiError::PhoneChanged,
        EnrollError::Database(error) => database_error(error, state.lock_timeout),
    }
}

/// The identity statement of a user who released a waiting request.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct IdentityCheck {
    /// Must be `true`: the user checked the person's identity.
    identity_checked: bool,
    /// `true` when the user also checked that the person holds the candidate's current phone.
    #[serde(default)]
    phone_checked: bool,
    /// The `phone_revision` the user saw; required with `phone_checked`.
    phone_revision: Option<i32>,
    /// How the person was checked: `in_person`, `phone_call`, `letter`, or `other` (default).
    received_via: Option<String>,
}

/// Record the identity check of a request filed in a phone session.
///
/// Requires `privacy.manage`. The request becomes `open` and completes as a recorded request
/// does: staff hand the export to the person, or run the erasure. With `phone_checked` the phone
/// is enrolled too; a `phone_revision` that is no longer current answers `409
/// candidate.phone_changed`, and the request stays waiting.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/privacy-requests/{id}/identity-check",
    tag = "privacy",
    operation_id = "recordPrivacyRequestIdentityCheck",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("id" = String, Path, format = "uuid", description = "The request ID."),
    ),
    request_body = IdentityCheck,
    responses(
        (status = 200, description = "The request, now `open`.", body = RequestEntry),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "The caller lacks privacy.manage or failed the origin check.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "No such request in the business unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Phone Changed: `phone_revision` is no longer the candidate's, nothing was recorded; or Conflict: the request is not waiting for an identity check.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "The candidate was anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "A statement is missing, or a field is invalid.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: a lock timeout rolled back the write and provides Retry-After. Outcome Unknown (`outcome-unknown`): the commit could have succeeded. Check the current state before retrying.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn identity_check(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    ApiJson(body): ApiJson<IdentityCheck>,
) -> Result<Json<RequestEntry>, ApiError> {
    let unit = scope.business_unit.id;
    let id = path_id(&raw_id)?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let write_error = |error| database_error(error, state.lock_timeout);
    let found = store::find(&mut tx, unit, id, None)
        .await
        .map_err(write_error)?
        .ok_or(ApiError::NotFound)?;
    scope.ctx.require(OrgPermission::PrivacyManage)?;
    // `privacy.manage` is users-only, so a key never reaches this line.
    let user = scope.ctx.user_id().ok_or(ApiError::Forbidden)?;
    require_identity_statement(body.identity_checked)?;
    let via = match body.received_via.as_deref() {
        None => ReceivedVia::Other,
        Some(value) => ReceivedVia::parse(value).ok_or_else(|| {
            invalid(
                "/received_via",
                "received_via.invalid",
                "Select how the person was checked.",
            )
        })?,
    };
    let phone_revision = match (body.phone_checked, body.phone_revision) {
        (true, Some(revision)) => Some(revision),
        (true, None) => {
            return Err(invalid(
                "/phone_revision",
                "phone_revision.required",
                "Name the phone revision you saw.",
            ));
        }
        (false, _) => None,
    };
    let candidate = repo::candidates::get_for_update(&mut tx, unit, found.candidate_id)
        .await
        .map_err(write_error)?
        .ok_or(ApiError::NotFound)?;
    if candidate.is_anonymized() {
        return Err(ApiError::CandidateAnonymized);
    }
    let waiting = store::find_for_update(&mut tx, unit, id)
        .await
        .map_err(write_error)?
        .filter(|request| request.status == RequestStatus::AwaitingIdentityCheck)
        .ok_or(ApiError::Conflict {
            detail: "The request is not waiting for an identity check.",
        })?;
    let now = state.clock.now();
    let trace = TraceId::parse(trace_id(&request_id));
    if let Some(revision) = phone_revision {
        enroll::enroll_phone(
            &mut tx,
            &state.digest_keys,
            unit,
            &candidate,
            revision,
            via,
            None,
            scope.ctx.actor(),
            trace.clone(),
            now,
        )
        .await
        .map_err(|error| enroll_error(error, &state))?;
    }
    let released = store::release(
        &mut tx,
        unit,
        waiting.id,
        Release {
            via: IdentityConfirmedVia::StaffCheck,
            checked_by: Some(user),
            phone_revision,
        },
    )
    .await
    .map_err(write_error)?
    .ok_or(ApiError::Conflict {
        detail: "The request is not waiting for an identity check.",
    })?;
    released
        .audit(
            &mut tx,
            scope.ctx.actor(),
            AuditEvent::PrivacyRequestIdentityChecked {
                request_id: released.id,
                via: IdentityConfirmedVia::StaffCheck,
            },
            trace,
            now,
        )
        .await
        .map_err(write_error)?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(RequestEntry::new(released, now)))
}

/// A request that arrived outside the portal.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordRequest {
    /// `export`, `erasure`, `human_review`, or `dispute`.
    kind: String,
    /// `in_person`, `phone_call`, `letter`, or `other`.
    received_via: String,
    /// The day the request arrived, from the candidate's creation through today.
    #[schema(format = "date")]
    received_on: String,
    /// Must be `true`: the user checked the person's identity.
    identity_checked: bool,
    /// `true` when the user also checked that the person holds the candidate's current phone.
    #[serde(default)]
    phone_checked: bool,
    /// The `phone_revision` the user saw; required with `phone_checked`.
    phone_revision: Option<i32>,
    /// Only for a human review.
    #[schema(value_type = Option<String>, format = "uuid")]
    ai_audit_entry_id: Option<Uuid>,
    /// An optional summary by staff, erased by anonymization.
    #[schema(min_length = 1, max_length = 2000)]
    message: Option<String>,
}

/// Record a privacy request that arrived by phone, in person, or by letter.
///
/// Requires `privacy.manage`. The user states that they checked the person's identity; with
/// `phone_checked` the phone is enrolled too (`409 candidate.phone_changed` when the revision is
/// stale, nothing recorded). The request is `open`, `requested_by: staff`, and its deadline counts
/// from `received_on`.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/privacy-requests",
    tag = "privacy",
    operation_id = "recordCandidatePrivacyRequest",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("candidate_id" = String, Path, format = "uuid", description = "The candidate's ID."),
    ),
    request_body = RecordRequest,
    responses(
        (status = 201, description = "The recorded request.", body = RequestEntry),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "The caller lacks privacy.manage or failed the origin check.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "No such candidate in the business unit, or the evaluation is not the candidate's.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Phone Changed: nothing was recorded; or Conflict: the candidate already has an erasure request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "The candidate was anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "A statement, date, kind or text is invalid.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: a lock timeout rolled back the write and provides Retry-After. Outcome Unknown (`outcome-unknown`): the commit could have succeeded. Check the current state before retrying.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn record_request(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    ApiJson(body): ApiJson<RecordRequest>,
) -> Result<(axum::http::StatusCode, Json<RequestEntry>), ApiError> {
    let unit = scope.business_unit.id;
    let candidate_id = CandidateId::from_uuid(path_id(&raw_id)?);
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let write_error = |error| database_error(error, state.lock_timeout);
    repo::candidates::get(&mut tx, unit, candidate_id)
        .await
        .map_err(write_error)?
        .ok_or(ApiError::NotFound)?;
    scope.ctx.require(OrgPermission::PrivacyManage)?;
    let user = scope.ctx.user_id().ok_or(ApiError::Forbidden)?;
    let candidate = repo::candidates::get_for_update(&mut tx, unit, candidate_id)
        .await
        .map_err(write_error)?
        .ok_or(ApiError::NotFound)?;
    if candidate.is_anonymized() {
        return Err(ApiError::CandidateAnonymized);
    }
    let kind = RequestKind::parse(&body.kind).ok_or_else(|| {
        invalid(
            "/kind",
            "kind.invalid",
            "Use export, erasure, human_review, or dispute.",
        )
    })?;
    let via = ReceivedVia::parse(&body.received_via).ok_or_else(|| {
        invalid(
            "/received_via",
            "received_via.invalid",
            "Select how the request arrived.",
        )
    })?;
    require_identity_statement(body.identity_checked)?;
    let phone_revision = match (body.phone_checked, body.phone_revision) {
        (true, Some(revision)) => Some(revision),
        (true, None) => {
            return Err(invalid(
                "/phone_revision",
                "phone_revision.required",
                "Name the phone revision you saw.",
            ));
        }
        (false, _) => None,
    };
    let now = state.clock.now();
    let received = received_on(&body.received_on, candidate.created_at, now)?;
    let received_date = received.to_zoned(jiff::tz::TimeZone::UTC).date();
    let evaluation = body.ai_audit_entry_id.map(AiAuditEntryId::from_uuid);
    if evaluation.is_some() && kind != RequestKind::HumanReview {
        return Err(invalid(
            "/ai_audit_entry_id",
            "ai_audit_entry_id.invalid",
            "Only a human review can name an AI evaluation.",
        ));
    }
    if let Some(message) = &body.message {
        validate_text(message, "message", 2000)?;
    }
    if let Some(evaluation) = evaluation
        && !store::evaluation_exists(&mut tx, unit, candidate_id, evaluation)
            .await
            .map_err(write_error)?
    {
        return Err(ApiError::NotFound);
    }
    if kind == RequestKind::Erasure
        && store::erasure_request(&mut tx, unit, candidate_id)
            .await
            .map_err(write_error)?
            .is_some()
    {
        return Err(ApiError::Conflict {
            detail: "The candidate already has an erasure request.",
        });
    }
    let trace = TraceId::parse(trace_id(&request_id));
    if let Some(revision) = phone_revision {
        enroll::enroll_phone(
            &mut tx,
            &state.digest_keys,
            unit,
            &candidate,
            revision,
            via,
            Some(received_date),
            scope.ctx.actor(),
            trace.clone(),
            now,
        )
        .await
        .map_err(|error| enroll_error(error, &state))?;
    }
    let country = repo::business_units::get(&mut tx, unit)
        .await
        .map_err(write_error)?
        .ok_or(ApiError::NotFound)?
        .country_code;
    let request = PrivacyRequest {
        id: Uuid::new_v4(),
        business_unit_id: unit,
        candidate_id,
        kind,
        status: RequestStatus::Open,
        ai_audit_entry_id: evaluation,
        message: body.message,
        resolution: None,
        response: None,
        resolved_by: None,
        requested_by: RequestedBy::Staff,
        due_at: kind.deadline(
            received,
            requests::deadlines(&country, candidate.country).map_err(write_error)?,
        ),
        execute_after: None,
        created_at: now,
        completed_at: None,
        intake: Intake {
            received_via: Some(via),
            identity_checked_by: Some(user),
            identity_confirmed_via: Some(IdentityConfirmedVia::StaffCheck),
            identity_checked_phone_revision: phone_revision,
        },
        completeness: None,
    };
    store::insert(&mut tx, &request)
        .await
        .map_err(write_error)?;
    request
        .audit(
            &mut tx,
            scope.ctx.actor(),
            AuditEvent::PrivacyRequestRecorded {
                request_id: request.id,
                kind,
                received_via: via,
                received_on: received_date,
            },
            trace,
            now,
        )
        .await
        .map_err(write_error)?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok((
        axum::http::StatusCode::CREATED,
        Json(RequestEntry::new(request, now)),
    ))
}

/// A withdrawal the person asked for outside the portal.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordWithdrawal {
    /// `in_person`, `phone_call`, `letter`, or `other`.
    received_via: String,
    /// The day the person asked, from the candidate's creation through today.
    #[schema(format = "date")]
    received_on: String,
    /// Must be `true`: the user checked the person's identity.
    identity_checked: bool,
}

/// Record a consent withdrawal that arrived outside the portal.
///
/// Requires `privacy.manage`. The user states that they checked the person's identity. The
/// withdrawal writes a `withdrawn` row with `source: staff_recorded` under the candidate's lock,
/// so every consent guard refuses the purpose at once; withdrawing a purpose that is not active
/// changes nothing and returns its state. There is no staff-recorded grant.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/consents/{purpose}/withdrawal",
    tag = "privacy",
    operation_id = "recordCandidateConsentWithdrawal",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("candidate_id" = String, Path, format = "uuid", description = "The candidate's ID."),
        ("purpose" = String, Path, description = "The consent purpose: `ai_scoring`, `interview_recording`, or `talent_pool`."),
    ),
    request_body = RecordWithdrawal,
    responses(
        (status = 200, description = "The purpose's state after the withdrawal.", body = ConsentStateBody),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "The caller lacks privacy.manage or failed the origin check.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "No such candidate in the business unit, or no such purpose.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "The candidate was anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "The identity statement is missing, or a date or delivery method is invalid.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: a lock timeout rolled back the write and provides Retry-After. Outcome Unknown (`outcome-unknown`): the commit could have succeeded. Check the current state before retrying.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn record_withdrawal(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_candidate, raw_purpose)): Path<(String, String, String)>,
    ApiJson(body): ApiJson<RecordWithdrawal>,
) -> Result<Json<ConsentStateBody>, ApiError> {
    let unit = scope.business_unit.id;
    let candidate_id = CandidateId::from_uuid(path_id(&raw_candidate)?);
    let purpose = Purpose::parse(&raw_purpose).ok_or(ApiError::NotFound)?;
    // Built on first use from the pool, so before the transaction holds a connection.
    let resumes = state.resume_queue().await?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let write_error = |error| database_error(error, state.lock_timeout);
    repo::candidates::get(&mut tx, unit, candidate_id)
        .await
        .map_err(write_error)?
        .ok_or(ApiError::NotFound)?;
    scope.ctx.require(OrgPermission::PrivacyManage)?;
    // `privacy.manage` is users-only, so a key never reaches this line.
    let user = scope.ctx.user_id().ok_or(ApiError::Forbidden)?;
    let candidate = repo::candidates::get_for_update(&mut tx, unit, candidate_id)
        .await
        .map_err(write_error)?
        .ok_or(ApiError::NotFound)?;
    if candidate.is_anonymized() {
        return Err(ApiError::CandidateAnonymized);
    }
    let via = ReceivedVia::parse(&body.received_via).ok_or_else(|| {
        invalid(
            "/received_via",
            "received_via.invalid",
            "Select how the person asked.",
        )
    })?;
    require_identity_statement(body.identity_checked)?;
    let now = state.clock.now();
    let received = received_on(&body.received_on, candidate.created_at, now)?
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date();
    let consent = ats_core::privacy::consents::withdraw_recorded(
        &mut tx,
        unit,
        candidate_id,
        purpose,
        user,
        via,
        received,
        now,
        TraceId::parse(trace_id(&request_id)),
    )
    .await
    .map_err(write_error)?;
    if purpose == Purpose::AiScoring {
        Hooks {
            keys: &state.digest_keys,
            queue: resumes,
        }
        .consent_withdrawn(&mut tx, unit, candidate_id)
        .await
        .map_err(write_error)?;
    }
    tx.commit().await.map_err(ApiError::commit_failed)?;
    tracing::info!(
        event = "privacy.consent.withdrawn_by_staff",
        purpose = purpose.as_str(),
        user_id = %user,
        trace_id = trace_id(&request_id),
        "consent recorded"
    );
    Ok(Json((&consent).into()))
}

/// The candidate confirms a request that waits for an identity check, after signing in with an
/// email link.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfirmRequest {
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

/// Confirmation returns the requested export attachment or the erasure receipt.
#[derive(ToSchema)]
#[serde(untagged)]
pub enum PortalConfirmation {
    Export(Box<CandidateExport>),
    Erasure(ErasureBody),
}

/// Confirm a request that was filed in a phone session.
///
/// Needs a portal session opened by an email link of the same candidate. An export downloads in
/// this session as `GET /v1/portal/export` does, and this session may repeat it for 24 hours after it
/// completed; an erasure runs under the 15-minute rule of
/// `POST /v1/portal/erasure` and answers its receipt. Writes `privacy_request.identity_checked`
/// with `identity_confirmed_via: email_link`.
#[utoipa::path(
    post,
    path = "/v1/portal/requests/{id}/confirm",
    tag = "portal",
    operation_id = "confirmPortalPrivacyRequest",
    params(("id" = String, Path, format = "uuid", description = "The request ID.")),
    request_body = ConfirmRequest,
    responses(
        (status = 200, description = "An export: the candidate export JSON as an attachment; an erasure: the receipt (`ErasureBody`).", body = PortalConfirmation),
        (status = 401, description = "A valid portal session is required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Identity Check Required: the session was opened by a phone code. Recent Sign-In Required (erasure). CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The candidate has no such request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Portal Session Changed; or Conflict: the request is not waiting for an identity check, or its export is no longer open to this session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "`confirm` is not `true`, or `session_reference` is missing.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: the candidate's record stayed locked by another change, or too many portal requests are in progress. Nothing was done; retry the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn confirm_portal_request(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    session: PortalSession,
    Path(raw_id): Path<String>,
    ApiJson(body): ApiJson<ConfirmRequest>,
) -> Result<Response, ApiError> {
    let ctx = session.admit(&state).await?;
    ctx.require_link_session()?;
    state.erasure.prepare().await.map_err(ApiError::from)?;
    let mut tx = ctx.tenant_tx(PortalAccess::Write).await?;
    ctx.check_session_reference(body.session_reference.as_deref())?;
    confirmed(body.confirm)?;
    let principal = &ctx.principal;
    let unit = principal.business_unit_id;
    let now = state.clock.now();
    let id = path_id(&raw_id)?;
    store::find(&mut tx, unit, id, Some(principal.candidate_id))
        .await?
        .ok_or(ApiError::NotFound)?;
    let request = store::find_for_update(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    let waiting = request.status == RequestStatus::AwaitingIdentityCheck;
    // A confirmed export whose download was interrupted is repeated without confirming again.
    let repeated = request.kind == RequestKind::Export
        && request.intake.identity_confirmed_via == Some(IdentityConfirmedVia::EmailLink);
    if !waiting && !repeated {
        return Err(ApiError::Conflict {
            detail: "The request is not waiting for an identity check.",
        });
    }
    if request.kind == RequestKind::Erasure
        && principal
            .created_at
            .checked_add(RECENT_SIGN_IN)
            .is_ok_and(|recent_until| recent_until < now)
    {
        return Err(ApiError::RecentSignInRequired);
    }
    let trace = TraceId::parse(trace_id(&request_id));
    let kind = if waiting {
        let released = store::release(
            &mut tx,
            unit,
            id,
            Release {
                via: IdentityConfirmedVia::EmailLink,
                checked_by: None,
                phone_revision: None,
            },
        )
        .await?
        .ok_or(ApiError::Conflict {
            detail: "The request is not waiting for an identity check.",
        })?;
        released
            .audit(
                &mut tx,
                Actor::Candidate(principal.candidate_id),
                AuditEvent::PrivacyRequestIdentityChecked {
                    request_id: id,
                    via: IdentityConfirmedVia::EmailLink,
                },
                trace.clone(),
                now,
            )
            .await?;
        released.kind
    } else {
        request.kind
    };
    let reference = CandidateRef {
        business_unit_id: unit,
        candidate_id: principal.candidate_id,
        at: now,
    };
    match kind {
        RequestKind::Export => {
            let actor = Actor::Candidate(principal.candidate_id);
            let audience = ExportAudience::Candidate(principal.clone());
            let storage = state.storage.as_ref().map(ConfiguredStore::store);
            let (export, sections) = export::begin(
                &mut tx,
                &reference,
                &Caller {
                    audience: &audience,
                    actor,
                    trace_id: trace.clone(),
                },
                ExportFor::Request(id),
                &export_context(&state, storage.as_deref(), principal.organization_id()),
            )
            .await
            .map_err(portal_export_error)?;
            tx.commit().await.map_err(ApiError::commit_failed)?;
            attachment(
                ExportStream {
                    state,
                    session: ExportSessionContext::Portal(Box::new(ctx)),
                    audience,
                    actor,
                    trace_id: trace,
                    export,
                },
                sections,
            )
        }
        RequestKind::Erasure => {
            let receipt = state
                .erasure
                .erase(
                    &mut tx,
                    &reference,
                    Requester::Candidate {
                        session_id: principal.session_id,
                        evidence_message_id: principal.evidence_message_id.clone(),
                    },
                    trace,
                )
                .await
                .map_err(privacy_error)?;
            tx.commit().await.map_err(ApiError::commit_failed)?;
            Ok(no_store(ErasureBody::from(receipt)).into_response())
        }
        RequestKind::HumanReview | RequestKind::Dispute => Err(ApiError::Conflict {
            detail: "The request is not waiting for an identity check.",
        }),
    }
}

fn privacy_error(error: PrivacyError) -> ApiError {
    match error {
        PrivacyError::NotFound | PrivacyError::Anonymized => ApiError::Unauthenticated,
        PrivacyError::IdentityCheckPending => ApiError::Conflict {
            detail: "The request waits for an identity check.",
        },
        PrivacyError::Database(error) => error.into(),
    }
}
