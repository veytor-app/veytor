//! Screening sessions (async screening spec §7.5, ADR 0018).
//!
//! The session, its text, and every redaction rule live in `ats-core`: these handlers check the
//! permission, run each write in one guarded transaction that re-reads the caller under the
//! locks (ADR 0007 §1), and map the result to the wire.

mod download;
pub(crate) use download::Downloads;

use ats_core::auth::permissions::{BusinessUnitFilter, OrgPermission, UnitPermission};
use ats_core::extensions::pii::PiiField;
use ats_core::ids::BusinessUnitId;
use ats_core::messaging::guard::{self, Caller, GuardError};
use ats_core::messaging::operations::{self, OperationError};
use ats_core::messaging::routing::{self, CallerScope};
use ats_core::messaging::start::{self, Services, Start, StartError};
use ats_core::messaging::view;
use ats_core::messaging::{ChannelKind, audio};
use ats_core::privacy::audit::TraceId;
use ats_core::repo;
use ats_core::tenancy::TenantTx;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde_json::Value;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{AuthContext, BusinessUnitScope, scope};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::masking::PersonMasker;
use crate::screening_contract::{
    ConfirmScreeningRecipient, ScreeningChannel, ScreeningChannelList, ScreeningSessionBody,
    ScreeningSessionCriterion, ScreeningSessionList, ScreeningSessionQuestion,
    ScreeningSessionSummary, ScreeningStartConflict, ScreeningTimelineEntry, StartScreening,
};

fn id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| ApiError::NotFound)
}

fn caller_scope(ctx: &AuthContext) -> CallerScope {
    match ctx.visible_business_units() {
        BusinessUnitFilter::All => CallerScope::Organization,
        BusinessUnitFilter::Only(units) => CallerScope::Units(units),
    }
}

/// Starting a screening sends to the candidate's address, so it needs both.
fn require_contact(scope: &BusinessUnitScope) -> Result<(), ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::ApplicationsManage)?;
    scope
        .ctx
        .require_in(unit, UnitPermission::CandidatesPiiRead)?;
    Ok(())
}

/// Whether the caller sees every PII field: free text can hold any of them (spec §8).
fn reveals(state: &AppState, scope: &BusinessUnitScope) -> bool {
    let masker = PersonMasker {
        masker: state.extensions.pii_masker.as_ref(),
        viewer: scope.ctx.viewer(),
        business_unit: scope.business_unit.id,
    };
    PiiField::ALL.into_iter().all(|field| masker.reveals(field))
}

fn guard_error(error: GuardError, state: &AppState) -> ApiError {
    match error {
        GuardError::Unauthenticated => ApiError::Unauthenticated,
        GuardError::Db(ats_core::db::DbError::LockTimeout) => {
            ApiError::lock_timeout(state.lock_timeout)
        }
        GuardError::Db(error) => error.into(),
    }
}

/// A guarded transaction whose caller still holds `permissions` in the unit under the locks.
async fn guarded(
    state: &AppState,
    ctx: &AuthContext,
    unit: BusinessUnitId,
    permissions: &[UnitPermission],
) -> Result<(TenantTx, jiff::Timestamp), ApiError> {
    let (tx, checked) = recheck(state, ctx, unit).await?;
    for permission in permissions {
        checked.permissions.require_in(unit, *permission)?;
    }
    Ok((tx, checked.now))
}

async fn recheck(
    state: &AppState,
    ctx: &AuthContext,
    unit: BusinessUnitId,
) -> Result<(TenantTx, guard::Rechecked), ApiError> {
    let caller = match ctx.session() {
        Some(session) => Caller::Session {
            user_id: session.user_id(),
            session_id: session.session_id(),
        },
        None => Caller::ApiKey {
            id: ctx.api_key_id().ok_or(ApiError::Forbidden)?,
            permissions: ctx.permissions(),
        },
    };
    let mut tx = ctx.guarded_tx(state.lock_timeout).await?;
    repo::organizations::lock(&mut tx)
        .await
        .map_err(|error| guard_error(error.into(), state))?;
    let checked = guard::recheck(&mut tx, caller, state.clock.as_ref())
        .await
        .map_err(|error| guard_error(error, state))?;
    let current_unit = repo::business_units::get(&mut tx, unit).await?;
    scope::resolve(&checked.permissions, current_unit)?;
    Ok((tx, checked))
}

fn timestamp(at: jiff::Timestamp) -> String {
    at.to_string()
}

fn stored<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, ApiError> {
    serde_json::from_value(value).map_err(ApiError::internal)
}

fn summary(row: view::Summary) -> Result<ScreeningSessionSummary, ApiError> {
    let sms = row.channel == "sms";
    Ok(ScreeningSessionSummary {
        id: row.id,
        application_id: row.application_id,
        candidate_id: row.candidate_id,
        channel: row.channel,
        status: row.status,
        end_reason: row.end_reason,
        recipient_unverified: row.recipient_unverified,
        recipient_confirmed: row.recipient_confirmed.map(stored).transpose()?,
        ai_review: row.ai_review,
        ai_review_refusal: row.ai_review_refusal,
        locale: row.locale,
        started_by: stored(row.started_by)?,
        started_at: timestamp(row.started_at),
        ended_at: row.ended_at.map(timestamp),
        overall_score: row.overall_score,
        overall_score_sender_unverified: row.overall_score.is_some() && sms,
    })
}

fn question(
    mut value: Value,
    scores: &mut std::collections::HashMap<
        Uuid,
        ats_core::repo::screening_answer_scores::QuestionScore,
    >,
    sms: bool,
) -> Result<ScreeningSessionQuestion, ApiError> {
    let id = stored(value["id"].take())?;
    Ok(ScreeningSessionQuestion {
        id,
        text: stored(value["text"].take())?,
        criteria: stored::<Vec<ScreeningSessionCriterion>>(value["criteria"].take())?,
        follow_up: stored(value["follow_up"].take())?,
        score: scores
            .remove(&id)
            .map(|row| crate::screening_contract::ScreeningScore {
                status: row.status,
                reason: row.reason,
                score: row.score.map(i32::from),
                criteria_results: row
                    .criteria_results
                    .map(|results| results.0)
                    .unwrap_or_default(),
                vague: row.vague.unwrap_or_default(),
                sender_unverified: sms,
            }),
    })
}

async fn session_body(
    tx: &mut TenantTx,
    state: &AppState,
    scope: &BusinessUnitScope,
    session: Uuid,
) -> Result<ScreeningSessionBody, ApiError> {
    let mut found = view::session(tx, scope.business_unit.id, session, reveals(state, scope))
        .await?
        .ok_or(ApiError::NotFound)?;
    let sms = found.header.channel == "sms";
    if !reveals(state, scope) {
        found.scores.clear();
        found.header.overall_score = None;
    }
    Ok(ScreeningSessionBody {
        summary: summary(found.header)?,
        questions: found
            .questions
            .into_iter()
            .map(|value| question(value, &mut found.scores, sms))
            .collect::<Result<_, _>>()?,
        timeline: found
            .timeline
            .into_iter()
            .map(|entry| ScreeningTimelineEntry {
                id: entry.id,
                direction: entry.direction,
                role: entry.role,
                turn: entry.turn,
                question_id: entry.question_id,
                content_kind: entry.content_kind,
                body: entry.body,
                template: entry.template,
                delivery_status: entry.delivery_status,
                outcome_code: entry.outcome_code,
                sender_unverified: entry.sender_unverified,
                audio: entry.audio.map(|(seconds, bytes)| {
                    crate::screening_contract::ScreeningAudio { seconds, bytes }
                }),
                transcript: entry.transcript,
                transcript_status: entry.transcript_status,
                at: timestamp(entry.at),
            })
            .collect(),
    })
}

fn channel_body(channel: ChannelKind, reason: Option<routing::Unavailable>) -> ScreeningChannel {
    ScreeningChannel {
        channel: channel.as_str(),
        available: reason.is_none(),
        reason: reason.map(routing::Unavailable::as_str),
    }
}

/// The channels that can reach the candidate of an application.
///
/// Needs `applications.manage` and `candidates.pii.read` in the unit.
#[utoipa::path(
    get,
    path = "/v1/business-units/{business_unit_id}/applications/{application_id}/screening/channels",
    tag = "screening",
    operation_id = "listScreeningChannels",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The channels, in the Country Pack's order.", body = ScreeningChannelList),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_screening_channels(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<Json<ScreeningChannelList>, ApiError> {
    let application = id(&raw)?;
    require_contact(&scope)?;
    let mut tx = scope.ctx.tenant_tx().await?;
    let routes = routing::channels(
        &mut tx,
        state.screening_hash_key.as_ref(),
        scope.business_unit.id,
        application,
        &caller_scope(&scope.ctx),
        &state.screening_served(),
    )
    .await?
    .ok_or(ApiError::NotFound)?;
    tx.commit().await?;
    Ok(Json(ScreeningChannelList {
        items: routes
            .iter()
            .map(|route| channel_body(route.channel, route.unavailable()))
            .collect(),
    }))
}

fn start_error(error: StartError, state: &AppState) -> ApiError {
    match error {
        StartError::NotFound => ApiError::NotFound,
        StartError::Anonymized => ApiError::CandidateAnonymized,
        StartError::AlreadyActive(session_id) => ApiError::ScreeningSessionActive { session_id },
        StartError::ChannelUnavailable(reasons) => ApiError::MessagingChannelUnavailable {
            channels: reasons
                .into_iter()
                .map(|(channel, reason)| channel_body(channel, Some(reason)))
                .collect(),
        },
        StartError::NotConfigured => ApiError::ScreeningNotConfigured,
        StartError::AttestationRequired => ApiError::Validation(vec![FieldError::with_code(
            "/contact_attestation".to_owned(),
            "contact_attestation.required".to_owned(),
            "Confirm that the candidate agreed to receive messages on this number.",
        )]),
        StartError::Db(ats_core::db::DbError::LockTimeout) => {
            ApiError::lock_timeout(state.lock_timeout)
        }
        StartError::Db(error) => error.into(),
    }
}

/// Start a screening.
///
/// Needs `applications.manage` and `candidates.pii.read` in the unit. The session, its opening
/// message, and the message's delivery are written together.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/applications/{application_id}/screening-sessions",
    tag = "screening",
    operation_id = "startScreening",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    request_body = StartScreening,
    responses(
        (status = 201, description = "The started session.", body = ScreeningSessionBody),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden, or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "`messaging-channel-unavailable` (with `channels`), `screening-session-active` (with `session_id`), or `screening-not-configured`.", body = ScreeningStartConflict, content_type = "application/problem+json"),
        (status = 410, description = "Candidate Anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: `channel`, or `/contact_attestation` for `whatsapp` and `sms`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn start_screening(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
    ApiJson(request): ApiJson<StartScreening>,
) -> Result<(StatusCode, Json<ScreeningSessionBody>), ApiError> {
    let application = id(&raw)?;
    require_contact(&scope)?;
    let channel = match request.channel.as_deref() {
        None => None,
        Some(name) => Some(ChannelKind::parse(name).ok_or_else(|| {
            ApiError::Validation(vec![FieldError::with_code(
                "/channel".to_owned(),
                "channel.unknown".to_owned(),
                "Use whatsapp, sms, or email.",
            )])
        })?),
    };
    let queue = state.screening_queues().await?;
    let unit = scope.business_unit.id;
    let (mut tx, now) = guarded(
        &state,
        &scope.ctx,
        unit,
        &[
            UnitPermission::ApplicationsManage,
            UnitPermission::CandidatesPiiRead,
        ],
    )
    .await?;
    let services = Services {
        hash_key: state.screening_hash_key.as_ref(),
        digest_keys: &state.digest_keys,
        queue,
    };
    let input = Start {
        application,
        channel,
        contact_attestation: request.contact_attestation == Some(true),
        started_by: scope.ctx.created_by(),
        scope: caller_scope(&scope.ctx),
        served: state.screening_served(),
        trace_id: TraceId::parse(trace_id(&request_id)),
        at: now,
    };
    let started = start::start(&mut tx, &services, unit, input)
        .await
        .map_err(|error| start_error(error, &state))?;
    let body = session_body(&mut tx, &state, &scope, started.session).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok((StatusCode::CREATED, Json(body)))
}

/// An application's screening sessions, newest first.
///
/// Needs `screening.read` in the unit.
#[utoipa::path(
    get,
    path = "/v1/business-units/{business_unit_id}/applications/{application_id}/screening-sessions",
    tag = "screening",
    operation_id = "listScreeningSessions",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The sessions.", body = ScreeningSessionList),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_screening_sessions(
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<Json<ScreeningSessionList>, ApiError> {
    let application = id(&raw)?;
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::ScreeningRead)?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let rows = view::list(&mut tx, unit, application)
        .await?
        .ok_or(ApiError::NotFound)?;
    tx.commit().await?;
    Ok(Json(ScreeningSessionList {
        items: rows.into_iter().map(summary).collect::<Result<_, _>>()?,
    }))
}

/// One screening session with its questions and messages.
///
/// Needs `screening.read` in the unit.
#[utoipa::path(
    get,
    path = "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}",
    tag = "screening",
    operation_id = "getScreeningSession",
    params(("business_unit_id" = String, Path, format = "uuid"), ("session_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The session.", body = ScreeningSessionBody),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_screening_session(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<Json<ScreeningSessionBody>, ApiError> {
    let session = id(&raw)?;
    scope
        .ctx
        .require_in(scope.business_unit.id, UnitPermission::ScreeningRead)?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let body = session_body(&mut tx, &state, &scope, session).await?;
    tx.commit().await?;
    Ok(Json(body))
}

fn operation_error(error: OperationError, state: &AppState, detail: &'static str) -> ApiError {
    match error {
        OperationError::NotFound => ApiError::NotFound,
        OperationError::Conflict => ApiError::Conflict { detail },
        OperationError::Db(ats_core::db::DbError::LockTimeout) => {
            ApiError::lock_timeout(state.lock_timeout)
        }
        OperationError::Db(error) => error.into(),
    }
}

/// Cancel an open screening session.
///
/// Needs `applications.manage` in the unit. Nothing pending is sent.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}/cancel",
    tag = "screening",
    operation_id = "cancelScreeningSession",
    params(("business_unit_id" = String, Path, format = "uuid"), ("session_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The cancelled session.", body = ScreeningSessionBody),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden, or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: the session has already ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn cancel_screening_session(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<Json<ScreeningSessionBody>, ApiError> {
    let session = id(&raw)?;
    let unit = scope.business_unit.id;
    let permissions = [UnitPermission::ApplicationsManage];
    scope.ctx.require_in(unit, permissions[0])?;
    let (mut tx, now) = guarded(&state, &scope.ctx, unit, &permissions).await?;
    operations::cancel(
        &mut tx,
        unit,
        session,
        scope.ctx.actor(),
        TraceId::parse(trace_id(&request_id)),
        now,
    )
    .await
    .map_err(|error| operation_error(error, &state, "The session has already ended."))?;
    let body = session_body(&mut tx, &state, &scope, session).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(body))
}

/// Confirm that a session's historical recipient was the candidate.
///
/// Needs `screening.manage` in the unit, which no API key holds. It releases the content that a
/// contact correction hid, and gives no withdrawn consent back.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}/confirm-recipient",
    tag = "screening",
    operation_id = "confirmScreeningRecipient",
    params(("business_unit_id" = String, Path, format = "uuid"), ("session_id" = String, Path, format = "uuid")),
    request_body = ConfirmScreeningRecipient,
    responses(
        (status = 200, description = "The session.", body = ScreeningSessionBody),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden, or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: the session is not marked.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: `confirmation` is not `true`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn confirm_screening_recipient(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
    ApiJson(request): ApiJson<ConfirmScreeningRecipient>,
) -> Result<Json<ScreeningSessionBody>, ApiError> {
    let session = id(&raw)?;
    let unit = scope.business_unit.id;
    let permissions = [UnitPermission::ScreeningManage];
    scope.ctx.require_in(unit, permissions[0])?;
    if request.confirmation != Some(true) {
        return Err(ApiError::Validation(vec![FieldError::with_code(
            "/confirmation".to_owned(),
            "confirmation.required".to_owned(),
            "Confirm that the recipient was the candidate.",
        )]));
    }
    let (mut tx, now) = guarded(&state, &scope.ctx, unit, &permissions).await?;
    operations::confirm_recipient(
        &mut tx,
        unit,
        session,
        scope.ctx.actor(),
        TraceId::parse(trace_id(&request_id)),
        now,
    )
    .await
    .map_err(|error| operation_error(error, &state, "The session is not marked."))?;
    let body = session_body(&mut tx, &state, &scope, session).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(body))
}

/// Play a screening answer. Each read checks the current recipient and staff access.
#[utoipa::path(
    get,
    path = "/v1/business-units/{business_unit_id}/screening-sessions/{session_id}/messages/{message_id}/audio",
    tag = "screening",
    operation_id = "getScreeningAudio",
    params(("business_unit_id" = String, Path, format = "uuid"), ("session_id" = String, Path, format = "uuid"),
        ("message_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The verified Ogg audio.", body = String, content_type = "audio/ogg",
            headers(("Cache-Control" = String), ("Referrer-Policy" = String))),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Audio unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Download capacity is in use. Retry the download.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_screening_audio(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, session, message)): Path<(String, String, String)>,
) -> Result<axum::response::Response, ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::ScreeningRead)?;
    download_audio(
        &state,
        &request_id,
        Access::Playback(&scope, id(&session)?),
        id(&message)?,
    )
    .await
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct HandoverList {
    items: Vec<HandoverItem>,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
struct HandoverItem {
    #[schema(value_type = String, format = "uuid")]
    message_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    session_id: Uuid,
    seconds: i64,
    bytes: i32,
    sha256: String,
}

async fn handover_tx(state: &AppState, scope: &BusinessUnitScope) -> Result<TenantTx, ApiError> {
    if scope.ctx.session().is_none() {
        return Err(ApiError::Forbidden);
    }
    scope.ctx.require(OrgPermission::PrivacyManage)?;
    let (tx, checked) = recheck(state, &scope.ctx, scope.business_unit.id).await?;
    checked.permissions.require(OrgPermission::PrivacyManage)?;
    Ok(tx)
}

/// List the recordings still available from an identity-checked export.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/privacy-requests/{request_id}/screening-audio",
    tag = "screening", operation_id = "listScreeningHandoverAudio",
    params(("business_unit_id" = String, Path, format = "uuid"), ("request_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Available recordings.", body = HandoverList),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Request unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_handover_audio(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, request)): Path<(String, String)>,
) -> Result<Json<HandoverList>, ApiError> {
    let mut tx = handover_tx(&state, &scope).await?;
    let rows = audio::handover(&mut tx, scope.business_unit.id, id(&request)?)
        .await?
        .ok_or(ApiError::NotFound)?;
    tx.commit().await?;
    Ok(Json(HandoverList {
        items: rows
            .into_iter()
            .map(|row| HandoverItem {
                message_id: row.message_id,
                session_id: row.session_id,
                seconds: row.seconds,
                bytes: row.bytes,
                sha256: row.sha256,
            })
            .collect(),
    }))
}

/// Download a recording for staff handover within seven days of completion.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/privacy-requests/{request_id}/screening-audio/{message_id}",
    tag = "screening", operation_id = "downloadScreeningHandoverAudio",
    params(("business_unit_id" = String, Path, format = "uuid"), ("request_id" = String, Path, format = "uuid"), ("message_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The verified Ogg attachment.", body = String, content_type = "audio/ogg", headers(("Cache-Control" = String), ("Referrer-Policy" = String), ("Content-Disposition" = String))),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Audio unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Download capacity is in use.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn download_handover_audio(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, request, message)): Path<(String, String, String)>,
) -> Result<axum::response::Response, ApiError> {
    scope.ctx.require(OrgPermission::PrivacyManage)?;
    download_audio(
        &state,
        &request_id,
        Access::Handover(&scope, id(&request)?),
        id(&message)?,
    )
    .await
}

enum Access<'a> {
    Playback(&'a BusinessUnitScope, Uuid),
    Handover(&'a BusinessUnitScope, Uuid),
    Portal(Uuid, Uuid),
}

impl Access<'_> {
    async fn authorize(
        &self,
        state: &AppState,
        message: Uuid,
    ) -> Result<(TenantTx, BusinessUnitId, audio::Playback), ApiError> {
        let (mut tx, unit, session) = match self {
            Self::Portal(org, request) => {
                let (tx, unit, reference) = audio::portal_recording(
                    &state.pool,
                    ats_core::ids::OrganizationId::from_uuid(*org),
                    state.lock_timeout,
                    *request,
                    message,
                    &state.digest_keys,
                )
                .await?
                .ok_or(ApiError::NotFound)?;
                return Ok((tx, unit, reference));
            }
            Self::Playback(scope, session) => {
                let unit = scope.business_unit.id;
                let (tx, _) =
                    guarded(state, &scope.ctx, unit, &[UnitPermission::ScreeningRead]).await?;
                if !reveals(state, scope) {
                    return Err(ApiError::NotFound);
                }
                (tx, unit, *session)
            }
            Self::Handover(scope, request) => {
                let unit = scope.business_unit.id;
                let mut tx = handover_tx(state, scope).await?;
                let session = audio::handover(&mut tx, unit, *request)
                    .await?
                    .unwrap_or_default()
                    .into_iter()
                    .find(|row| row.message_id == message)
                    .ok_or(ApiError::NotFound)?
                    .session_id;
                (tx, unit, session)
            }
        };
        let reference = audio::playback(&mut tx, unit, session, message)
            .await?
            .ok_or(ApiError::NotFound)?;
        Ok((tx, unit, reference))
    }
}

async fn download_audio(
    state: &AppState,
    request_id: &Option<Extension<RequestId>>,
    access: Access<'_>,
    message: Uuid,
) -> Result<axum::response::Response, ApiError> {
    use ats_core::privacy::audit::{AuditEvent, NewAuditEntry, Subject};
    use axum::response::IntoResponse;
    let (tx, _, reference) = access.authorize(state, message).await?;
    let organization = tx.organization_id();
    tx.commit().await?;
    let permit = state
        .screening_downloads
        .reserve(organization.as_uuid())
        .ok_or(ApiError::ScreeningAudioBusy)?;
    let store = state.storage.as_ref().ok_or(ApiError::NotFound)?.store();
    let bytes = reference
        .read(store.as_ref(), organization)
        .await
        .map_err(|_| ApiError::NotFound)?;
    let (mut tx, unit, current) =
        access
            .authorize(state, message)
            .await
            .map_err(|error| match error {
                ApiError::Forbidden | ApiError::Unauthenticated => ApiError::NotFound,
                other => other,
            })?;
    if current != reference {
        return Err(ApiError::NotFound);
    }
    let (actor, request) = match access {
        Access::Portal(_, id) => (
            ats_core::privacy::audit::Actor::Candidate(reference.candidate()),
            Some(id),
        ),
        Access::Playback(scope, _) => (scope.ctx.actor(), None),
        Access::Handover(scope, id) => (scope.ctx.actor(), Some(id)),
    };
    repo::audit_logs::append(
        &mut tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor,
            subject: Subject::Candidate(reference.candidate()),
            event: AuditEvent::ScreeningAudioAccessed {
                message_id: message,
                request_id: request,
            },
            trace_id: TraceId::parse(trace_id(request_id)),
            occurred_at: state.clock.now(),
        },
    )
    .await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    let mut response = (
        [
            (axum::http::header::CONTENT_TYPE, "audio/ogg"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
            (axum::http::header::REFERRER_POLICY, "no-referrer"),
        ],
        download::body(bytes, permit),
    )
        .into_response();
    if request.is_some() {
        response.headers_mut().insert(
            axum::http::header::CONTENT_DISPOSITION,
            axum::http::HeaderValue::from_static("attachment"),
        );
    }
    Ok(response)
}

/// Redeem the candidate's export link, rechecking its original proof at byte admission.
#[utoipa::path(
    get, path = "/v1/export-files/screening-audio/{token}", operation_id = "downloadExportScreeningAudio",
    tag = "screening", security(()),
    params(("token" = String, Path, description = "The audio link from a candidate export.")),
    responses(
        (status = 200, description = "Verified Ogg bytes.", body = String, content_type = "audio/ogg",
            headers(("Cache-Control" = String), ("Referrer-Policy" = String))),
        (status = 404, description = "Audio unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Download capacity is in use.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn download_export_audio(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    crate::auth::ClientIp(ip): crate::auth::ClientIp,
    token: Result<Path<String>, axum::extract::rejection::PathRejection>,
) -> Result<axum::response::Response, ApiError> {
    ats_core::messaging::page::take_ip(&state.pool, ip, state.clock.now())
        .await?
        .map_err(|retry_after| ApiError::RateLimited { retry_after })?;
    let Path(token) = token.map_err(|_| ApiError::NotFound)?;
    let (org, request, message) = state
        .screening
        .as_ref()
        .and_then(|config| config.page_key.verify_export_audio(&token))
        .ok_or(ApiError::NotFound)?;
    download_audio(&state, &request_id, Access::Portal(org, request), message).await
}
