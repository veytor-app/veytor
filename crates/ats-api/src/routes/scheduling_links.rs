//! The staff operations on scheduling links and the interviews of an application (interview
//! scheduling spec §7.4, §7.6). No response carries a token or a booking URL, except the answer
//! to a share.

use ats_core::auth::permissions::UnitPermission;
use ats_core::extensions::pii::PiiField;
use ats_core::ids::{
    ApplicationId, BusinessUnitId, InterviewerPoolId, ScheduledEventId, SchedulingLinkId, UserId,
};
use ats_core::privacy::audit::TraceId;
use ats_core::scheduling::booking::change::{self, CancelError};
use ats_core::scheduling::booking::delivery::booking_url;
use ats_core::scheduling::booking::links::{
    self, EventRecord, LinkError, LinkInput, LinkRecord, Violation,
};
use ats_core::scheduling::pools::{Eligibility, Interviewer, Writer};
use axum::extract::{Path, Query, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use jiff::Timestamp;

use crate::app::AppState;
use crate::auth::{AuthContext, BusinessUnitScope};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::jobs::{CreatedByBody, FindingBody, PrincipalKind, finding_body};
use crate::routes::masking::PersonMasker;
use crate::routes::scheduling::InterviewerEligibility;
use crate::routes::team::end_guarded;
use crate::routes::team::path_id;
use crate::routes::users::{begin_user_write, permit_target, require_users_manage};
use crate::scheduling_contract::{
    CancelInterview, CreateSchedulingLink, InterviewBusinessUnit, InterviewCandidate, InterviewJob,
    InterviewReminder, ResendSchedulingLink, ScheduledInterview, ScheduledInterviewList,
    SchedulingInterviewer, SchedulingInterviewerEligibility, SchedulingLink,
    SchedulingLinkCreateConflict, SchedulingLinkCreateRefusal, SchedulingLinkList,
    SchedulingPoolName, SharedSchedulingLink, UpcomingInterview, UpcomingInterviewList,
};

fn writer(
    state: &AppState,
    ctx: &AuthContext,
    request_id: &Option<Extension<RequestId>>,
) -> Writer {
    Writer {
        actor: ctx.actor(),
        trace_id: TraceId::parse(trace_id(request_id)),
        now: state.clock.now(),
    }
}

fn violations(found: Vec<Violation>) -> ApiError {
    ApiError::Validation(
        found
            .into_iter()
            .map(|v| FieldError::with_code(v.pointer, v.code, v.message))
            .collect(),
    )
}

fn invalid(pointer: &str, code: &str, message: &str) -> ApiError {
    ApiError::Validation(vec![FieldError::with_code(pointer, code, message)])
}

fn interviewer_eligibility(interviewer: Interviewer) -> SchedulingInterviewerEligibility {
    SchedulingInterviewerEligibility {
        eligibility: match interviewer.eligibility() {
            Eligibility::Eligible => InterviewerEligibility::Eligible,
            Eligibility::NotConnected => InterviewerEligibility::NotConnected,
            Eligibility::NeedsReconnect => InterviewerEligibility::NeedsReconnect,
            Eligibility::NoPreferences => InterviewerEligibility::NoPreferences,
            Eligibility::NoAccess => InterviewerEligibility::NoAccess,
        },
        user: SchedulingInterviewer {
            id: interviewer.user_id.as_uuid(),
            display_name: interviewer.display_name,
        },
    }
}

/// `closed` is what an operation answers for a link that is over.
fn link_error(error: LinkError, closed: ApiError, lock_timeout: std::time::Duration) -> ApiError {
    match error {
        LinkError::NotFound => ApiError::NotFound,
        LinkError::ApplicationHeld => ApiError::ApplicationHeld,
        LinkError::Anonymized => ApiError::CandidateAnonymized,
        LinkError::NotConnected(interviewers) => ApiError::CalendarNotConnected {
            interviewers: interviewers
                .into_iter()
                .map(interviewer_eligibility)
                .collect(),
        },
        LinkError::Exists(link) => ApiError::SchedulingLinkExists {
            link_id: link.as_uuid(),
            errors: vec![FieldError::with_code(
                "",
                "scheduling.link_exists",
                "The application already has a link for its stage.",
            )],
        },
        LinkError::PoolArchived => invalid(
            "/pool_id",
            "scheduling.pool_archived",
            "The pool is archived.",
        ),
        LinkError::NoAccess => invalid(
            "/interviewer_user_id",
            "scheduling.interviewer_without_access",
            "This user cannot interview in the business unit.",
        ),
        LinkError::Title(findings) => ApiError::Validation(
            findings
                .into_iter()
                .map(|finding| {
                    FieldError::with_code(
                        "/title",
                        finding.code(),
                        "The title breaks a rule of the legal guardrail.",
                    )
                })
                .collect(),
        ),
        LinkError::Closed => closed,
        LinkError::Db(error) => crate::routes::team::database_error(error, lock_timeout),
    }
}

fn closed() -> ApiError {
    ApiError::Conflict {
        detail: "The link is cancelled, expired, or completed. Create a new one.",
    }
}

fn pool_name((id, name): (uuid::Uuid, String)) -> SchedulingPoolName {
    SchedulingPoolName { id, name }
}

fn interview(event: EventRecord, masker: &PersonMasker<'_>) -> ScheduledInterview {
    let full_name = event
        .candidate_name
        .as_deref()
        .and_then(|name| masker.field(PiiField::FullName, "full_name", name, &mut Vec::new()));
    ScheduledInterview {
        id: event.id.as_uuid(),
        link_id: event.link_id.as_uuid(),
        application_id: event.application_id.as_uuid(),
        candidate: InterviewCandidate {
            id: event.candidate_id.as_uuid(),
            full_name,
        },
        job: InterviewJob {
            id: event.job_id.as_uuid(),
            title: event.job_title,
        },
        title: event.title,
        starts_at: event.starts_at.to_string(),
        ends_at: event.ends_at.to_string(),
        interviewer: SchedulingInterviewer {
            id: event.interviewer.0,
            display_name: event.interviewer.1,
        },
        interviewer_unavailable: event.interviewer_unavailable,
        pool: event.pool.map(pool_name),
        status: event.status,
        cancel_reason: event.cancel_reason,
        calendar_sync: event.calendar_sync,
        calendar_sync_reason: event.calendar_sync_reason,
        video_url: event.video_url,
        candidate_time_zone: event.candidate_time_zone,
        reminder_channel: event.reminder_channel,
        confirmation_channel: event.confirmation_channel,
        confirmation_delivery: event.confirmation_delivery,
        candidate_notified: event.candidate_notified,
        reminders: event
            .reminders
            .into_iter()
            .map(|reminder| InterviewReminder {
                recipient: reminder.recipient,
                offset_kind: reminder.offset_kind,
                channel: reminder.channel,
                status: reminder.status,
                outcome_code: reminder.outcome_code,
            })
            .collect(),
        booked_at: event.booked_at.to_string(),
        cancelled_at: event.cancelled_at.map(|at| at.to_string()),
    }
}

fn creator(stored: &serde_json::Value) -> Option<CreatedByBody> {
    let kind = match stored.get("kind")?.as_str()? {
        "user" => PrincipalKind::User,
        "api_key" => PrincipalKind::ApiKey,
        _ => return None,
    };
    let id = stored.get("id")?.as_str()?.parse().ok()?;
    Some(CreatedByBody { kind, id })
}

fn link_body(
    link: LinkRecord,
    title_findings: Vec<FindingBody>,
    events: Vec<ScheduledInterview>,
) -> Result<SchedulingLink, ApiError> {
    let malformed = || ApiError::internal("a stored scheduling link is malformed");
    Ok(SchedulingLink {
        id: link.id.as_uuid(),
        application_id: link.application_id.as_uuid(),
        stage_id: link.stage_id,
        pool: link.pool.map(pool_name),
        interviewer: link
            .interviewer
            .map(|(id, display_name)| SchedulingInterviewer { id, display_name }),
        title: link.title,
        title_findings,
        duration_minutes: u16::try_from(link.duration_minutes).map_err(|_| malformed())?,
        min_notice_minutes: u32::try_from(link.min_notice_minutes).map_err(|_| malformed())?,
        horizon_days: u16::try_from(link.horizon_days).map_err(|_| malformed())?,
        status: link.status,
        expires_at: link.expires_at.to_string(),
        link_version: u32::try_from(link.link_version).map_err(|_| malformed())?,
        reschedule_count: u16::try_from(link.reschedule_count).map_err(|_| malformed())?,
        invitation_channel: link.invitation_channel,
        invitation_delivery: link.invitation_delivery,
        shared_at: link.shared_at.map(|at| at.to_string()),
        created_by: creator(&link.created_by).ok_or_else(malformed)?,
        created_at: link.created_at.to_string(),
        events,
    })
}

fn masker<'a>(state: &'a AppState, ctx: &'a AuthContext, unit: BusinessUnitId) -> PersonMasker<'a> {
    PersonMasker {
        masker: state.extensions.pii_masker.as_ref(),
        viewer: ctx.viewer(),
        business_unit: unit,
    }
}

/// A link with its interviews, read in the write's transaction.
async fn with_events(
    state: &AppState,
    scope: &BusinessUnitScope,
    tx: &mut ats_core::tenancy::TenantTx,
    link: LinkRecord,
    title_findings: Vec<FindingBody>,
) -> Result<SchedulingLink, ApiError> {
    let unit = scope.business_unit.id;
    let masker = masker(state, &scope.ctx, unit);
    let events = links::events(tx, unit, link.application_id)
        .await
        .map_err(|error| link_error(error, closed(), state.lock_timeout))?
        .into_iter()
        .filter(|event| event.link_id == link.id)
        .map(|event| interview(event, &masker))
        .collect();
    link_body(link, title_findings, events)
}

fn application_id(raw: &str) -> Result<ApplicationId, ApiError> {
    path_id(raw).map(ApplicationId::from_uuid)
}

fn link_id(raw: &str) -> Result<SchedulingLinkId, ApiError> {
    path_id(raw).map(SchedulingLinkId::from_uuid)
}

/// Create a scheduling link and send its invitation.
///
/// Requires `scheduling.manage`. A candidate without an email or a phone is never a reason to
/// refuse.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/scheduling-links", tag = "scheduling",
    operation_id = "createSchedulingLink",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    request_body = CreateSchedulingLink,
    responses(
        (status = 201, description = "The link.", body = SchedulingLink),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `scheduling.manage`; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: not in this business unit of your organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Calendar-not-connected (no eligible interviewer, with the reason per user in `interviewers`) or application-held.", body = SchedulingLinkCreateConflict, content_type = "application/problem+json"),
        (status = 410, description = "Candidate-anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: the body, `scheduling.link_exists` (at the pointer `\"\"`, with `existing_link_id`), an archived pool, an interviewer without `interviews.feedback.write` in the unit, or a guardrail finding at `/title`.", body = SchedulingLinkCreateRefusal, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn create_scheduling_link(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_application)): Path<(String, String)>,
    ApiJson(request): ApiJson<CreateSchedulingLink>,
) -> Result<(StatusCode, Json<SchedulingLink>), ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::SchedulingManage)?;
    let application = application_id(&raw_application)?;
    let new = links::validate(LinkInput {
        pool: request.pool_id.map(InterviewerPoolId::from_uuid),
        interviewer: request.interviewer_user_id.map(UserId::from_uuid),
        title: request.title,
        duration_minutes: request.duration_minutes,
        min_notice_minutes: request.min_notice_minutes,
        horizon_days: request.horizon_days,
        expires_in_days: request.expires_in_days,
    })
    .map_err(violations)?;
    let writer = writer(&state, &scope.ctx, &request_id);
    let queue = state.invitation_emails().await?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let (link, warnings) = links::create(&mut tx, unit, application, new, &writer, queue)
        .await
        .map_err(|error| link_error(error, closed(), state.lock_timeout))?;
    let warnings = warnings.into_iter().map(finding_body).collect();
    let body = with_events(&state, &scope, &mut tx, link, warnings).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok((StatusCode::CREATED, Json(body)))
}

/// The scheduling links of an application, newest first, with their interviews.
///
/// Requires `scheduling.read`.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/scheduling-links", tag = "scheduling",
    operation_id = "listSchedulingLinks",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The application's links with their interviews.", body = SchedulingLinkList),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `scheduling.read`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: not in this business unit of your organization.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_scheduling_links(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_application)): Path<(String, String)>,
) -> Result<Json<SchedulingLinkList>, ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::SchedulingRead)?;
    let application = application_id(&raw_application)?;
    let mut tx = scope.ctx.tenant_tx().await?;
    let found = links::list(&mut tx, unit, application)
        .await
        .map_err(|error| link_error(error, closed(), state.lock_timeout))?;
    let mut events = links::events(&mut tx, unit, application)
        .await
        .map_err(|error| link_error(error, closed(), state.lock_timeout))?;
    tx.commit().await?;
    let masker = masker(&state, &scope.ctx, unit);
    let mut items = Vec::with_capacity(found.len());
    for link in found {
        let (mine, others): (Vec<_>, Vec<_>) = events
            .into_iter()
            .partition(|event| event.link_id == link.id);
        events = others;
        let mine = mine
            .into_iter()
            .map(|event| interview(event, &masker))
            .collect();
        items.push(link_body(link, Vec::new(), mine)?);
    }
    Ok(Json(SchedulingLinkList { items }))
}

/// Send a scheduling link again.
///
/// Requires `scheduling.manage`. Ends every older link.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/resend", tag = "scheduling",
    operation_id = "resendSchedulingLink",
    params(("business_unit_id" = String, Path, format = "uuid"), ("link_id" = String, Path, format = "uuid")),
    request_body = ResendSchedulingLink,
    responses(
        (status = 200, description = "The link.", body = SchedulingLink),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `scheduling.manage`; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: not in this business unit of your organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: a cancelled, expired, or completed link cannot be resent.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate-anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn resend_scheduling_link(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_link)): Path<(String, String)>,
    ApiJson(request): ApiJson<ResendSchedulingLink>,
) -> Result<Json<SchedulingLink>, ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::SchedulingManage)?;
    let id = link_id(&raw_link)?;
    let expires_in_days = request
        .expires_in_days
        .map(links::valid_expiry)
        .transpose()
        .map_err(|wrong| violations(vec![wrong]))?;
    let writer = writer(&state, &scope.ctx, &request_id);
    let queue = state.invitation_emails().await?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let link = links::resend(&mut tx, unit, id, expires_in_days, &writer, queue)
        .await
        .map_err(|error| link_error(error, closed(), state.lock_timeout))?;
    let body = with_events(&state, &scope, &mut tx, link, Vec::new()).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(body))
}

/// Get a scheduling link to hand to the candidate.
///
/// Requires `scheduling.manage`. Ends every older link and answers the new booking URL, once.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/share", tag = "scheduling",
    operation_id = "shareSchedulingLink",
    params(("business_unit_id" = String, Path, format = "uuid"), ("link_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The link and its URL. Never stored.", body = SharedSchedulingLink, headers(("Cache-Control" = String, description = "`no-store`."))),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `scheduling.manage`; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: not in this business unit of your organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: a cancelled, expired, or completed link cannot be shared.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate-anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn share_scheduling_link(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_link)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::SchedulingManage)?;
    let id = link_id(&raw_link)?;
    let origin = state
        .auth
        .public_origin
        .clone()
        .ok_or_else(|| ApiError::internal("a share needs PUBLIC_ORIGIN"))?;
    let writer = writer(&state, &scope.ctx, &request_id);
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let link = links::share(&mut tx, unit, id, &writer)
        .await
        .map_err(|error| link_error(error, closed(), state.lock_timeout))?;
    let version = link.link_version;
    let link = with_events(&state, &scope, &mut tx, link, Vec::new()).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    // Only after the commit: the token of a version that was never stored is never made.
    let url = booking_url(&origin, &state.scheduling_link_key, id, version);
    Ok((
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(SharedSchedulingLink { link, url }),
    )
        .into_response())
}

/// Cancel a scheduling link.
///
/// Requires `scheduling.manage`.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/cancel", tag = "scheduling",
    operation_id = "cancelSchedulingLink",
    params(("business_unit_id" = String, Path, format = "uuid"), ("link_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The link.", body = SchedulingLink),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `scheduling.manage`; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: not in this business unit of your organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Scheduling-change-closed: the link is not `open` or `booked`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn cancel_scheduling_link(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_link)): Path<(String, String)>,
) -> Result<Json<SchedulingLink>, ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::SchedulingManage)?;
    let id = link_id(&raw_link)?;
    let writer = writer(&state, &scope.ctx, &request_id);
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let link = links::cancel(&mut tx, unit, id, &writer, state.scheduling_queues())
        .await
        .map_err(|error| link_error(error, ApiError::SchedulingChangeClosed, state.lock_timeout))?;
    let body = with_events(&state, &scope, &mut tx, link, Vec::new()).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(body))
}

/// The interviews of an application, newest first.
///
/// Requires `scheduling.read`.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/interviews", tag = "scheduling",
    operation_id = "listApplicationInterviews",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Newest first.", body = ScheduledInterviewList),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `scheduling.read`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: not in this business unit of your organization.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_application_interviews(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_application)): Path<(String, String)>,
) -> Result<Json<ScheduledInterviewList>, ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::SchedulingRead)?;
    let application = application_id(&raw_application)?;
    let mut tx = scope.ctx.tenant_tx().await?;
    let events = links::events(&mut tx, unit, application)
        .await
        .map_err(|error| link_error(error, closed(), state.lock_timeout))?;
    tx.commit().await?;
    let masker = masker(&state, &scope.ctx, unit);
    let items = events
        .into_iter()
        .map(|event| interview(event, &masker))
        .collect();
    Ok(Json(ScheduledInterviewList { items }))
}

/// Cancel an interview.
///
/// Requires `scheduling.manage`. The candidate is told by email, or `candidate_notified` is
/// false. With `reopen_link` the candidate may book again with the same link.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/interviews/{event_id}/cancel", tag = "scheduling",
    operation_id = "cancelInterview",
    params(("business_unit_id" = String, Path, format = "uuid"), ("event_id" = String, Path, format = "uuid")),
    request_body = CancelInterview,
    responses(
        (status = 200, description = "The interview.", body = ScheduledInterview),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `scheduling.manage`; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: not in this business unit of your organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Scheduling-change-closed: already cancelled or started.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn cancel_interview(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_event)): Path<(String, String)>,
    ApiJson(request): ApiJson<CancelInterview>,
) -> Result<Json<ScheduledInterview>, ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::SchedulingManage)?;
    let id = ScheduledEventId::from_uuid(path_id(&raw_event)?);
    let writer = writer(&state, &scope.ctx, &request_id);
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    change::cancel_interview(
        &mut tx,
        state.scheduling_queues(),
        unit,
        id,
        request.reopen_link,
        &writer,
    )
    .await
    .map_err(|error| match error {
        CancelError::NotFound => ApiError::NotFound,
        CancelError::Closed => ApiError::SchedulingChangeClosed,
        CancelError::Db(error) => crate::routes::team::database_error(error, state.lock_timeout),
    })?;
    let event = links::event(&mut tx, unit, id)
        .await
        .map_err(|error| link_error(error, closed(), state.lock_timeout))?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    let masker = masker(&state, &scope.ctx, unit);
    Ok(Json(interview(event, &masker)))
}

/// Which of the caller's interviews to list, by their start.
#[derive(serde::Deserialize)]
pub struct InterviewWindow {
    from: Option<String>,
    to: Option<String>,
}

/// Your confirmed interviews, soonest first.
///
/// A user session only. Each interview is listed only while you have access to its business unit
/// and hold `interviews.feedback.write` there.
#[utoipa::path(
    get, path = "/v1/me/interviews", tag = "scheduling",
    operation_id = "listMyInterviews",
    params(
        ("from" = Option<String>, Query, format = DateTime, description = "Only interviews that start at or after this instant."),
        ("to" = Option<String>, Query, format = DateTime, description = "Only interviews that start before this instant."),
    ),
    responses(
        (status = 200, description = "The interviews.", body = ScheduledInterviewList),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller is an API key.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: a bad instant.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_my_interviews(
    State(state): State<AppState>,
    ctx: AuthContext,
    Query(window): Query<InterviewWindow>,
) -> Result<Json<ScheduledInterviewList>, ApiError> {
    ctx.require_user_session()?;
    let user = ctx.user_id().ok_or(ApiError::Forbidden)?;
    let instant = |pointer: &str, value: Option<String>| {
        value
            .map(|value| value.parse::<Timestamp>())
            .transpose()
            .map_err(|_| {
                invalid(
                    pointer,
                    "scheduling.instant_invalid",
                    "Use an RFC 3339 instant.",
                )
            })
    };
    let (from, to) = (instant("/from", window.from)?, instant("/to", window.to)?);
    let mut tx = ctx.tenant_tx().await?;
    let events = links::of_interviewer(&mut tx, user, from, to)
        .await
        .map_err(|error| link_error(error, closed(), state.lock_timeout))?;
    tx.commit().await?;
    let items = events
        .into_iter()
        .map(|(unit, event)| interview(event, &masker(&state, &ctx, unit)))
        .collect();
    Ok(Json(ScheduledInterviewList { items }))
}

/// A user's coming interviews.
///
/// The confirmed interviews that have not started, in every business unit, soonest first: what
/// deactivating the user would leave without an interviewer. Needs `users.manage`, and
/// `owners.manage` for an owner.
#[utoipa::path(
    get, path = "/v1/users/{user_id}/interviews", tag = "scheduling",
    operation_id = "listUserInterviews",
    params(("user_id" = String, Path, format = "uuid", description = "The user's ID.")),
    responses(
        (status = 200, description = "The interviews.", body = UpcomingInterviewList),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `users.manage`, or `owners.manage` for an owner; or an API key on an owner or an admin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such user in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: a lock wait timed out (`Retry-After` says when to retry).", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn list_user_interviews(
    State(state): State<AppState>,
    ctx: AuthContext,
    Path(raw_id): Path<String>,
) -> Result<Json<UpcomingInterviewList>, ApiError> {
    let id = UserId::from_uuid(path_id(&raw_id)?);
    require_users_manage(&ctx)?;
    // The deactivation's own checks of the caller and the target, so the two cannot differ.
    let (mut tx, standing) = begin_user_write(&state, &ctx, None).await?;
    let outcome = async {
        let user = ats_core::repo::users::get(&mut tx, id)
            .await?
            .ok_or(ApiError::NotFound)?;
        permit_target(&standing, user.org_role)?;
        Ok::<_, ApiError>(links::coming(&mut tx, user.id).await?)
    }
    .await;
    let (coming, total) = end_guarded(tx, outcome, state.lock_timeout).await?;
    let items = coming
        .into_iter()
        .map(|interview| UpcomingInterview {
            id: interview.id.as_uuid(),
            business_unit: InterviewBusinessUnit {
                id: interview.business_unit.0,
                name: interview.business_unit.1,
            },
            application_id: interview.application_id.as_uuid(),
            job_title: interview.job_title,
            starts_at: interview.starts_at.to_string(),
        })
        .collect();
    Ok(Json(UpcomingInterviewList { items, total }))
}
