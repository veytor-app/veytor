//! Authenticated pipeline routes.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde::Deserialize as _;
use serde::de::IntoDeserializer;
use serde::de::value::{Error as ValueError, StrDeserializer};

use ats_core::auth::permissions::UnitPermission;
use ats_core::auth::sessions;
use ats_core::db::DbError;
use ats_core::extensions::pii::PiiField;
use ats_core::ids::{
    ApplicationId, BusinessUnitId, CandidateId, JobId, JobOfferId, PipelineStageId, UserId,
};
use ats_core::pipeline::applications::{self, ApplicationError, Dispatch, Intake, Move, MoveItem};
use ats_core::pipeline::automations;
use ats_core::pipeline::stages::{self, Automation, StageError, StagePatch};
use ats_core::privacy::audit::{AuditEvent, NewAuditEntry, PipelineStageField, Subject, TraceId};
use ats_core::repo;
use ats_core::resumes::staff as resumes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::http::header::{AUTHORIZATION, HeaderMap};
use axum::response::sse::Sse;
use axum::{Extension, Json};
use serde::de::DeserializeOwned;
use serde_json::Value;
use uuid::Uuid;

use ats_core::tenancy::TenantTx;

use crate::app::AppState;
use crate::auth::{AuthContext, BusinessUnitScope, Principal, StreamGuard, session_token};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::live;
use crate::pipeline_contract::{
    BulkPipelineMoveConflict, BulkStageMove, CandidateApplications, CreatePipelineApplication,
    CreatePipelineStage, GetPipelineBoard, GetPipelineEvents, ListPipelineApplications,
    ListPipelineStages, LiveOfferApplication, MovePipelineApplication, MovePipelineApplications,
    PipelineApplication, PipelineApplicationCard, PipelineApplicationPage, PipelineAutomationRun,
    PipelineBoard, PipelineBoardColumn, PipelineBoardJob, PipelineCandidate, PipelineFilters,
    PipelineIntakeConflict, PipelineMoveConflict, PipelinePrincipal, PipelineScorecardCounts,
    PipelineStage, PipelineStages, PipelineTransition, StageEntryAutomation,
    StageEntryAutomationInput, StalePipelineApplication, UpdatePipelineStage,
};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::distance;
use crate::routes::fit::Fits;
use crate::routes::jobs::{created_by, job_id};
use crate::routes::masking::PersonMasker;
use crate::routes::team::database_error;

fn decode<T: DeserializeOwned>(value: Value) -> Result<T, ApiError> {
    serde_json::from_value(value).map_err(|_| ApiError::internal("invalid stored pipeline value"))
}

fn timestamp(micros: i64) -> Result<String, ApiError> {
    jiff::Timestamp::from_microsecond(micros)
        .map(|timestamp| timestamp.to_string())
        .map_err(|_| ApiError::internal("invalid stored pipeline timestamp"))
}

impl From<Automation> for StageEntryAutomation {
    fn from(automation: Automation) -> Self {
        match automation {
            Automation::SendAssessment {
                id,
                template_id,
                passing_score,
                advance_to_stage_id,
                expires_in_days,
            } => Self::SendAssessment {
                id,
                template_id,
                passing_score,
                advance_to_stage_id,
                expires_in_days: Some(expires_in_days),
            },
            Automation::SendCandidateEmail { id, subject, body } => {
                Self::SendCandidateEmail { id, subject, body }
            }
            Automation::NotifyUsers {
                id,
                user_ids,
                message,
            } => Self::NotifyUsers {
                id,
                user_ids,
                message,
            },
        }
    }
}

impl From<StageEntryAutomation> for Automation {
    fn from(automation: StageEntryAutomation) -> Self {
        match automation {
            StageEntryAutomation::SendAssessment {
                id,
                template_id,
                passing_score,
                advance_to_stage_id,
                expires_in_days,
            } => Self::SendAssessment {
                id,
                template_id,
                passing_score,
                advance_to_stage_id,
                expires_in_days: expires_in_days.unwrap_or(stages::DEFAULT_ASSESSMENT_EXPIRY_DAYS),
            },
            StageEntryAutomation::SendCandidateEmail { id, subject, body } => {
                Self::SendCandidateEmail { id, subject, body }
            }
            StageEntryAutomation::NotifyUsers {
                id,
                user_ids,
                message,
            } => Self::NotifyUsers {
                id,
                user_ids,
                message,
            },
        }
    }
}

fn stage_body(stage: repo::pipeline::Stage) -> Result<PipelineStage, ApiError> {
    Ok(PipelineStage {
        id: stage.id,
        job_id: stage.job_id,
        category: decode(Value::String(stage.category))?,
        default_key: decode(stage.default_key.map_or(Value::Null, Value::String))?,
        name: stage.name,
        position: stage.position,
        entry_automations: stage
            .entry_automations_json
            .0
            .into_iter()
            .map(StageEntryAutomation::from)
            .collect(),
        has_scorecard_template: stage.has_scorecard_template,
        archived_at: stage.archived_at.map(timestamp).transpose()?,
        created_at: timestamp(stage.created_at)?,
        updated_at: timestamp(stage.updated_at)?,
    })
}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages", tag = "pipeline",
    operation_id = "listPipelineStages",
    description = "List a job's pipeline stages in board order. Requires jobs.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid"), ListPipelineStages),
    responses(
        (status = 200, description = "The pipeline stages.", body = PipelineStages),
        (status = 400, description = "Malformed query.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The job is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_pipeline_stages(
    scope: BusinessUnitScope,
    Path((_, raw_job)): Path<(String, String)>,
    Query(query): Query<ListPipelineStages>,
) -> Result<Json<PipelineStages>, ApiError> {
    let job = job_id(&raw_job)?;
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::JobsRead)?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    repo::jobs::get(&mut tx, unit, job)
        .await?
        .ok_or(ApiError::NotFound)?;
    let stages =
        repo::pipeline::list_stages(&mut tx, unit, job, query.include_archived == Some(true))
            .await?;
    tx.commit().await?;
    Ok(Json(PipelineStages {
        items: stages
            .into_iter()
            .map(stage_body)
            .collect::<Result<_, _>>()?,
    }))
}

fn stage_error(error: StageError, lock_timeout: std::time::Duration) -> ApiError {
    match error {
        StageError::Database(error) => database_error(error, lock_timeout),
        StageError::Position(error) => ApiError::internal(error),
        StageError::NotFound => ApiError::NotFound,
        StageError::JobState(status) => ApiError::JobTransitionConflict { status },
        StageError::Conflict(detail) => ApiError::PipelineConflict { detail },
        StageError::Automation(issue) => ApiError::Validation(vec![FieldError::with_code(
            issue.pointer,
            issue.code,
            issue.message,
        )]),
        StageError::Name => invalid("/name", "Enter a stage name of one to 60 characters."),
        StageError::Placement => invalid(
            "/after_stage_id",
            "Choose a different active stage of this job.",
        ),
    }
}

fn invalid(pointer: &str, message: &str) -> ApiError {
    ApiError::Validation(vec![FieldError::new(pointer, message)])
}

async fn record_stage_change(
    tx: &mut TenantTx,
    scope: &BusinessUnitScope,
    job: JobId,
    event: AuditEvent,
    request_id: &Option<Extension<RequestId>>,
    now: jiff::Timestamp,
) -> Result<(), DbError> {
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(scope.business_unit.id),
            actor: scope.ctx.actor(),
            subject: Subject::Job(job),
            trace_id: TraceId::parse(trace_id(request_id)),
            occurred_at: now,
            event,
        },
    )
    .await?;
    Ok(())
}

async fn validate_automations(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    inputs: Vec<StageEntryAutomationInput>,
    lock_timeout: std::time::Duration,
) -> Result<Vec<Automation>, ApiError> {
    if inputs.len() > 5 {
        return Err(ApiError::Validation(vec![FieldError::with_code(
            "/entry_automations",
            "automation.too_many",
            "Use at most five stage-entry automations.",
        )]));
    }
    // Membership and user status changes take the same organization lock.
    if inputs
        .iter()
        .any(|input| matches!(input, StageEntryAutomationInput::NotifyUsers { .. }))
    {
        repo::organizations::lock(tx)
            .await
            .map_err(|error| database_error(error, lock_timeout))?;
    }
    let mut ids = BTreeSet::new();
    let mut automations = Vec::with_capacity(inputs.len());
    for (index, input) in inputs.into_iter().enumerate() {
        let pointer = format!("/entry_automations/{index}");
        let automation = match input {
            StageEntryAutomationInput::SendAssessment {
                id,
                template_id,
                passing_score,
                advance_to_stage_id,
                expires_in_days,
            } => Automation::SendAssessment {
                id: id.unwrap_or_else(Uuid::new_v4),
                template_id,
                passing_score,
                advance_to_stage_id,
                expires_in_days: expires_in_days.unwrap_or(stages::DEFAULT_ASSESSMENT_EXPIRY_DAYS),
            },
            StageEntryAutomationInput::SendCandidateEmail { id, subject, body } => {
                let subject_len = subject.chars().count();
                if !(1..=200).contains(&subject_len) || subject.chars().any(char::is_control) {
                    return Err(invalid(
                        &format!("{pointer}/subject"),
                        "Enter an email subject of one to 200 characters.",
                    ));
                }
                if !(1..=5000).contains(&body.chars().count()) || body.contains('\0') {
                    return Err(invalid(
                        &format!("{pointer}/body"),
                        "Enter an email body of one to 5,000 characters without null characters.",
                    ));
                }
                validate_placeholders(&subject, &format!("{pointer}/subject"))?;
                validate_placeholders(&body, &format!("{pointer}/body"))?;
                Automation::SendCandidateEmail {
                    id: id.unwrap_or_else(Uuid::new_v4),
                    subject,
                    body,
                }
            }
            StageEntryAutomationInput::NotifyUsers {
                id,
                user_ids,
                message,
            } => {
                let recipients: BTreeSet<_> = user_ids.iter().copied().collect();
                if !(1..=20).contains(&user_ids.len()) || recipients.len() != user_ids.len() {
                    return Err(invalid(
                        &format!("{pointer}/user_ids"),
                        "Choose one to 20 distinct recipients.",
                    ));
                }
                if message
                    .as_ref()
                    .is_some_and(|message| message.chars().count() > 1000 || message.contains('\0'))
                {
                    return Err(invalid(
                        &format!("{pointer}/message"),
                        "Use at most 1,000 characters without null characters.",
                    ));
                }
                for (recipient, id) in user_ids.iter().copied().enumerate() {
                    if !automations::recipient_can_read(tx, unit, UserId::from_uuid(id)).await? {
                        return Err(ApiError::Validation(vec![FieldError::with_code(
                            format!("{pointer}/user_ids/{recipient}"),
                            "automation.recipient_without_access",
                            "Choose an active recipient with access to applications and candidate personal data in this unit.",
                        )]));
                    }
                }
                Automation::NotifyUsers {
                    id: id.unwrap_or_else(Uuid::new_v4),
                    user_ids,
                    message,
                }
            }
        };
        let id = match &automation {
            Automation::SendCandidateEmail { id, .. }
            | Automation::NotifyUsers { id, .. }
            | Automation::SendAssessment { id, .. } => *id,
        };
        if !ids.insert(id) {
            return Err(ApiError::Validation(vec![FieldError::with_code(
                format!("{pointer}/id"),
                "automation.duplicate_id",
                "Use a distinct ID for each automation.",
            )]));
        }
        automations.push(automation);
    }
    Ok(automations)
}

fn validate_placeholders(mut text: &str, pointer: &str) -> Result<(), ApiError> {
    while let Some((_, placeholder)) = text.split_once("{{") {
        match placeholder.split_once("}}") {
            Some(("candidate_name" | "job_title" | "company_name", rest)) => text = rest,
            _ => {
                return Err(ApiError::Validation(vec![FieldError::with_code(
                    pointer,
                    "automation.unknown_placeholder",
                    "Use only candidate_name, job_title or company_name placeholders.",
                )]));
            }
        }
    }
    Ok(())
}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages", tag = "pipeline",
    operation_id = "createPipelineStage",
    description = "Create a pipeline stage. Requires jobs.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid")),
    request_body = CreatePipelineStage,
    responses(
        (status = 200, description = "Replay of a stage creation with the same request key.", body = PipelineStage),
        (status = 201, description = "Created.", body = PipelineStage),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "pipeline-conflict or job-state-conflict.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid name or placement.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]

pub async fn create_pipeline_stage(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_job)): Path<(String, String)>,
    ApiJson(request): ApiJson<CreatePipelineStage>,
) -> Result<(StatusCode, Json<PipelineStage>), ApiError> {
    let job = job_id(&raw_job)?;
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::JobsManage)?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let now = state.clock.now();
    let (stage, created) = stages::create_idempotent(
        &mut tx,
        unit,
        job,
        &request.name,
        request.after_stage_id.map(PipelineStageId::from_uuid),
        request.request_key,
        now,
    )
    .await
    .map_err(|error| stage_error(error, state.lock_timeout))?;
    if created {
        let event = AuditEvent::PipelineStageCreated { stage_id: stage.id };
        record_stage_change(&mut tx, &scope, job, event, &request_id, now)
            .await
            .map_err(|error| database_error(error, state.lock_timeout))?;
    }
    let body = stage_body(stage)?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    state.live.notify_poll();
    Ok((
        if created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        Json(body),
    ))
}

#[utoipa::path(
    patch, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}", tag = "pipeline",
    operation_id = "updatePipelineStage",
    description = "Update a pipeline stage. Requires jobs.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid"), ("stage_id" = String, Path, format = "uuid")),
    request_body = UpdatePipelineStage,
    responses(
        (status = 200, description = "Success.", body = PipelineStage),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "pipeline-conflict or job-state-conflict.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid name, placement, or automation.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]

pub async fn update_pipeline_stage(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_job, raw_stage)): Path<(String, String, String)>,
    ApiJson(request): ApiJson<UpdatePipelineStage>,
) -> Result<Json<PipelineStage>, ApiError> {
    let job = job_id(&raw_job)?;
    let stage = Uuid::parse_str(&raw_stage).map_err(|_| ApiError::NotFound)?;
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::JobsManage)?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let now = state.clock.now();
    let changed_fields = [
        request.name.is_some().then_some(PipelineStageField::Name),
        request
            .after_stage_id
            .is_some()
            .then_some(PipelineStageField::Position),
        request
            .entry_automations
            .is_some()
            .then_some(PipelineStageField::EntryAutomations),
    ]
    .into_iter()
    .flatten()
    .collect();
    let entry_automations = match request.entry_automations {
        Some(inputs) => {
            Some(validate_automations(&mut tx, unit, inputs, state.lock_timeout).await?)
        }
        None => None,
    };
    let patch = StagePatch {
        name: request.name,
        after_stage_id: request
            .after_stage_id
            .map(|after| after.map(PipelineStageId::from_uuid)),
        entry_automations,
        expected_entry_automations: request
            .expected_entry_automations
            .map(|entries| entries.into_iter().map(Automation::from).collect()),
    };
    let stage = stages::update(
        &mut tx,
        unit,
        job,
        PipelineStageId::from_uuid(stage),
        patch,
        now,
    )
    .await
    .map_err(|error| stage_error(error, state.lock_timeout))?;
    let event = AuditEvent::PipelineStageUpdated {
        stage_id: stage.id,
        changed_fields,
    };
    record_stage_change(&mut tx, &scope, job, event, &request_id, now)
        .await
        .map_err(|error| database_error(error, state.lock_timeout))?;
    let body = stage_body(stage)?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    state.live.notify_poll();
    Ok(Json(body))
}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/archive", tag = "pipeline",
    operation_id = "archivePipelineStage",
    description = "Archive an empty pipeline stage. Requires jobs.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid"), ("stage_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = PipelineStage),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "pipeline-conflict or job-state-conflict.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]

pub async fn archive_pipeline_stage(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_job, raw_stage)): Path<(String, String, String)>,
) -> Result<Json<PipelineStage>, ApiError> {
    let job = job_id(&raw_job)?;
    let stage = Uuid::parse_str(&raw_stage).map_err(|_| ApiError::NotFound)?;
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::JobsManage)?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let now = state.clock.now();
    let stage = stages::archive(&mut tx, unit, job, PipelineStageId::from_uuid(stage), now)
        .await
        .map_err(|error| stage_error(error, state.lock_timeout))?;
    let event = AuditEvent::PipelineStageArchived { stage_id: stage.id };
    record_stage_change(&mut tx, &scope, job, event, &request_id, now)
        .await
        .map_err(|error| database_error(error, state.lock_timeout))?;
    let body = stage_body(stage)?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    state.live.notify_poll();
    Ok(Json(body))
}

pub(crate) fn application_error(
    error: ApplicationError,
    lock_timeout: std::time::Duration,
) -> ApiError {
    match error {
        ApplicationError::Database(error) => database_error(error, lock_timeout),
        ApplicationError::NotFound => ApiError::NotFound,
        ApplicationError::Anonymized => ApiError::CandidateAnonymized,
        ApplicationError::JobState(status) => ApiError::JobTransitionConflict { status },
        ApplicationError::PipelineNotReady => ApiError::PipelineNotReady,
        ApplicationError::Exists(application_id) => ApiError::ApplicationExists {
            application_id: application_id.as_uuid(),
        },
        ApplicationError::InvalidItems => {
            invalid("/items", "Choose one to 100 distinct applications.")
        }
        ApplicationError::SameStage => invalid("/to_stage_id", "Choose a different target stage."),
        ApplicationError::WrongTarget => invalid("/to_stage_id", "Choose a stage of this job."),
        ApplicationError::WrongJob => invalid("/items", "Choose applications of this job."),
        ApplicationError::ArchivedTarget => ApiError::PipelineConflict {
            detail: "The target stage is archived.",
        },
        ApplicationError::Stale(items) => items.first().map_or_else(
            || ApiError::internal("stage conflict has no application"),
            |item| ApiError::StageConflict {
                current_stage: item.current_stage.as_uuid(),
                revision: item.revision,
            },
        ),
        ApplicationError::OfferLive(held) => held.first().map_or_else(
            || ApiError::internal("offer conflict has no offer"),
            |(_, offer)| ApiError::OfferLive {
                offer_id: offer.as_uuid(),
            },
        ),
    }
}

fn card_body(
    state: &AppState,
    scope: &BusinessUnitScope,
    card: repo::applications::Card,
    warned: &HashSet<Uuid>,
    fits: &Fits,
) -> Result<PipelineApplicationCard, ApiError> {
    let masker = state.extensions.pii_masker.as_ref();
    let viewer = scope.ctx.viewer();
    let unit = scope.business_unit.id;
    let mask = |field, text: Option<String>| {
        if card.anonymized {
            return None;
        }
        text.and_then(|text| masker.mask(viewer, unit, field, &text).into_option())
    };
    Ok(PipelineApplicationCard {
        id: card.id,
        job_id: card.job_id,
        candidate: PipelineCandidate {
            id: card.candidate_id,
            full_name: mask(PiiField::FullName, card.full_name),
            email: mask(PiiField::Email, card.email),
            anonymized: card.anonymized,
        },
        stage_id: card.current_stage_id,
        source: decode(Value::String(card.source))?,
        revision: card.revision,
        stage_entered_at: timestamp(card.stage_entered_at)?,
        created_at: timestamp(card.created_at)?,
        scorecards: PipelineScorecardCounts {
            requested: u16::try_from(card.scorecards_requested)
                .map_err(|_| ApiError::internal("invalid requested scorecard count"))?,
            submitted: u16::try_from(card.scorecards_submitted)
                .map_err(|_| ApiError::internal("invalid submitted scorecard count"))?,
        },
        fit: fits.of(card.id),
        unconfirmed: card.automations_held,
        confirmed_after_move: false,
        authenticity_warning: warned.contains(&card.id),
    })
}

/// The cards whose resume document warns.
async fn warned<'a>(
    tx: &mut TenantTx,
    state: &AppState,
    unit: BusinessUnitId,
    cards: impl IntoIterator<Item = &'a repo::applications::Card>,
) -> Result<HashSet<Uuid>, ApiError> {
    let applications: Vec<Uuid> = cards.into_iter().map(|card| card.id).collect();
    if applications.is_empty() {
        return Ok(HashSet::new());
    }
    Ok(resumes::warned_applications(
        tx,
        &state.digest_keys,
        unit,
        &applications,
        state.clock.now(),
    )
    .await?)
}

pub(crate) async fn application_body(
    tx: &mut TenantTx,
    state: &AppState,
    scope: &BusinessUnitScope,
    application: ApplicationId,
) -> Result<PipelineApplication, ApiError> {
    application_bodies(tx, state, scope, &[application.as_uuid()])
        .await?
        .pop()
        .ok_or(ApiError::NotFound)
}

/// Each of `applications` as this viewer reads it, in that order. Everything is read in sets, so
/// the statements do not grow with the applications; every answer that holds an application is
/// built here, so its masking rules are in one place.
async fn application_bodies(
    tx: &mut TenantTx,
    state: &AppState,
    scope: &BusinessUnitScope,
    applications: &[Uuid],
) -> Result<Vec<PipelineApplication>, ApiError> {
    let unit = scope.business_unit.id;
    let mut cards: HashMap<Uuid, repo::applications::Card> =
        repo::applications::get_cards(tx, unit, applications)
            .await?
            .into_iter()
            .map(|card| (card.id, card))
            .collect();
    if applications.iter().any(|id| !cards.contains_key(id)) {
        return Err(ApiError::NotFound);
    }
    let jobs: Vec<Uuid> = cards.values().map(|card| card.job_id).collect();
    let mut histories = repo::applications::histories(tx, unit, &jobs, applications).await?;
    let mut automation_runs =
        repo::stage_automation_runs::summaries_of(tx, unit, applications).await?;
    let masker = PersonMasker {
        masker: state.extensions.pii_masker.as_ref(),
        viewer: scope.ctx.viewer(),
        business_unit: unit,
    };
    let mut masked_fields = Vec::new();
    let mut documents =
        resumes::application_documents(tx, &state.digest_keys, unit, applications).await?;
    // Distance says where a candidate lives, so it is masked as their address is, and nothing is
    // read for a caller who may not see it.
    let mut distances = if masker.reveals(PiiField::PostalAddress) {
        let cards: Vec<&repo::applications::Card> = cards.values().collect();
        distance::of_cards(tx, state, scope, &cards, Some(&documents)).await?
    } else {
        masked_fields.push("distance".to_owned());
        HashMap::new()
    };
    let fits = Fits::read(tx, state, unit, applications).await?;
    let warned = resumes::warned_documents(tx, unit, &documents, state.clock.now()).await?;
    let mut intakes =
        crate::routes::staff_intake::application_intakes(tx, state, scope, applications).await?;

    applications
        .iter()
        .map(|id| {
            let card = cards.remove(id).ok_or(ApiError::NotFound)?;
            let history = histories
                .remove(id)
                .unwrap_or_default()
                .into_iter()
                .map(|transition| history_body(transition, scope))
                .collect::<Result<_, ApiError>>()?;
            let automation_runs = automation_runs
                .remove(id)
                .unwrap_or_default()
                .into_iter()
                .map(automation_run_body)
                .collect::<Result<_, ApiError>>()?;
            Ok(PipelineApplication {
                resume_document_id: documents.remove(id),
                automation_runs,
                card: card_body(state, scope, card, &warned, &fits)?,
                history,
                intake: intakes.remove(id),
                distance: distances.remove(id),
                masked_fields: masked_fields.clone(),
            })
        })
        .collect()
}

fn history_body(
    transition: repo::applications::Transition,
    scope: &BusinessUnitScope,
) -> Result<PipelineTransition, ApiError> {
    Ok(PipelineTransition {
        id: transition.id.as_uuid(),
        from_stage_id: transition.from_stage_id,
        to_stage_id: transition.to_stage_id,
        moved_by: decode::<PipelinePrincipal>(transition.moved_by)?
            .for_reader(scope.ctx.permissions(), scope.business_unit.id),
        moved_at: timestamp(transition.moved_at)?,
        bulk_move_id: transition.bulk_move_id,
    })
}

fn automation_run_body(
    run: repo::stage_automation_runs::RunSummary,
) -> Result<PipelineAutomationRun, ApiError> {
    Ok(PipelineAutomationRun {
        id: run.id.as_uuid(),
        transition_id: run.transition_id,
        automation_id: run.automation_id,
        automation_type: decode(Value::String(run.automation_type))?,
        status: decode(Value::String(run.status))?,
        outcome_code: run
            .outcome_code
            .map(|code| decode(Value::String(code)))
            .transpose()?,
        completed_at: run.completed_at.map(timestamp).transpose()?,
    })
}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications", tag = "pipeline",
    operation_id = "createPipelineApplication",
    description = "Create a staff application. Requires applications.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid")),
    request_body = CreatePipelineApplication,
    responses(
        (status = 201, description = "Created.", body = PipelineApplication),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "application-exists with the existing application_id, job-state-conflict, or pipeline-not-ready.", body = PipelineIntakeConflict, content_type = "application/problem+json"),
        (status = 410, description = "candidate-anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid input.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]

pub async fn create_pipeline_application(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_job)): Path<(String, String)>,
    ApiJson(request): ApiJson<CreatePipelineApplication>,
) -> Result<(StatusCode, Json<PipelineApplication>), ApiError> {
    let job = job_id(&raw_job)?;
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::ApplicationsManage)?;
    let queue = state.stage_entry_queue().await?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let input = Intake {
        job,
        candidate: CandidateId::from_uuid(request.candidate_id),
        created_by: created_by(&scope.ctx),
        dispatch: Dispatch::Enqueue,
        source: "staff",
        referral_link: None,
        trace_id: TraceId::parse(trace_id(&request_id)),
        at: state.clock.now(),
    };
    let application = applications::create(&mut tx, unit, input, queue)
        .await
        .map_err(|error| application_error(error, state.lock_timeout))?;
    ats_core::spam::detect::enqueue(&mut tx, unit, application).await?;
    let body = application_body(&mut tx, &state, &scope, application).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    state.live.notify_poll();
    Ok((StatusCode::CREATED, Json(body)))
}

fn page_limit(limit: Option<&str>, field: &str) -> Result<u16, ApiError> {
    let limit = limit.unwrap_or("50");
    let digits = limit.strip_prefix(['+', '-']).unwrap_or(limit);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ApiError::MalformedRequest);
    }
    limit
        .parse::<u16>()
        .ok()
        .filter(|limit| (1..=100).contains(limit))
        .ok_or_else(|| invalid(field, "Choose a page size from one to 100."))
}

const SEARCH_UNAVAILABLE: &str = "Search is unavailable for this viewer.";

/// The search and filter parameters of §7.11, validated. A viewer who sees the name or the email
/// masked gets `search.unavailable` for any `q` before anything else is read of it, so the answer
/// depends on no value and no term (a search would be an oracle for the masked fields).
fn search_filters(
    state: &AppState,
    scope: &BusinessUnitScope,
    filters: PipelineFilters,
) -> Result<repo::applications::SearchFilters, ApiError> {
    if filters.q.is_some()
        && !state.extensions.pii_masker.reveals(
            scope.ctx.viewer(),
            scope.business_unit.id,
            &[PiiField::FullName, PiiField::Email],
        )
    {
        return Err(ApiError::Validation(vec![FieldError::with_code(
            "/q",
            "search.unavailable",
            SEARCH_UNAVAILABLE,
        )]));
    }
    if filters.q.as_ref().is_some_and(|q| q.chars().count() > 100) {
        return Err(invalid("/q", "Use at most 100 characters."));
    }
    if filters.q.as_ref().is_some_and(|q| q.contains('\0')) {
        return Err(invalid("/q", "Remove the null character."));
    }
    let time = |value: Option<String>, pointer: &str| {
        value
            .map(|text| {
                text.parse::<jiff::Timestamp>()
                    .ok()
                    .filter(|at| {
                        at.as_microsecond() >= repo::applications::PG_MIN_UNIX_MICROSECONDS
                    })
                    .ok_or_else(|| {
                        invalid(
                            pointer,
                            "Use an RFC 3339 timestamp, such as 2026-01-31T09:30:00Z.",
                        )
                    })
            })
            .transpose()
    };
    let entered_after = time(filters.entered_after, "/entered_after")?;
    let entered_before = time(filters.entered_before, "/entered_before")?;
    if entered_after
        .zip(entered_before)
        .is_some_and(|(after, before)| after > before)
    {
        return Err(invalid(
            "/entered_after",
            "Choose a start that is not later than the end.",
        ));
    }
    let scorecards = filters
        .scorecards
        .map(|status| {
            let text: StrDeserializer<'_, ValueError> = status.as_str().into_deserializer();
            repo::applications::ScorecardStatus::deserialize(text)
                .map_err(|_| invalid("/scorecards", "Choose pending, complete, or none."))
        })
        .transpose()?;
    Ok(repo::applications::SearchFilters {
        q: filters.q,
        entered_after,
        entered_before,
        scorecards,
    })
}

fn search_too_short() -> ApiError {
    ApiError::Validation(vec![FieldError::with_code(
        "/q",
        "search.too_short",
        "Type at least three letters or digits.",
    )])
}

fn application_page(
    state: &AppState,
    scope: &BusinessUnitScope,
    mut cards: Vec<repo::applications::Card>,
    limit: u16,
    warned: &HashSet<Uuid>,
    fits: &Fits,
) -> Result<PipelineApplicationPage, ApiError> {
    let limit = usize::from(limit);
    let more = cards.len() > limit;
    cards.truncate(limit);
    let next_cursor = cards.last().filter(|_| more).map(|card| card.cursor());
    let items = cards
        .into_iter()
        .map(|card| card_body(state, scope, card, warned, fits))
        .collect::<Result<_, _>>()?;
    Ok(PipelineApplicationPage { items, next_cursor })
}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/pipeline", tag = "pipeline",
    operation_id = "getPipelineBoard",
    description = "Read the live board. Requires applications.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid"), GetPipelineBoard, PipelineFilters),
    responses(
        (status = 200, description = "Success.", body = PipelineBoard),
        (status = 400, description = "Malformed query.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "pipeline-not-ready.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid limit or filters, search.too_short, or search.unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]

pub async fn get_pipeline_board(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_job)): Path<(String, String)>,
    Query(query): Query<GetPipelineBoard>,
) -> Result<Json<PipelineBoard>, ApiError> {
    let job = job_id(&raw_job)?;
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::ApplicationsRead)?;
    let limit = page_limit(query.limit_per_stage.as_deref(), "/limit_per_stage")?;
    let filters = search_filters(&state, &scope, query.filters)?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    // The live position first (spec §7.10): every later statement of this read
    // then shows every event below it.
    let horizon = ats_core::pipeline::events::read_horizon(&mut tx).await?;
    let events_position = state.live.seal(
        scope.ctx.organization_id,
        job,
        ats_core::pipeline::events::Position::at_horizon(horizon),
    );
    let filtered = !filters.is_empty();
    let rows = if filtered {
        match repo::applications::board_filtered(&mut tx, unit, job, limit + 1, &filters).await? {
            repo::applications::Searched::Found(rows) => rows,
            repo::applications::Searched::TermTooShort => return Err(search_too_short()),
        }
    } else {
        repo::applications::board(&mut tx, unit, job, limit + 1).await?
    };
    let warned = warned(
        &mut tx,
        &state,
        unit,
        rows.iter().flat_map(|row| &row.cards.0),
    )
    .await?;
    // One read for the cards of every column, without each column's extra row.
    let shown: Vec<Uuid> = rows
        .iter()
        .flat_map(|row| row.cards.0.iter().take(usize::from(limit)))
        .map(|card| card.id)
        .collect();
    let fits = Fits::read(&mut tx, &state, unit, &shown).await?;
    tx.commit().await?;
    let header = rows.first().ok_or(ApiError::NotFound)?;
    let job = PipelineBoardJob {
        id: header.job_id,
        title: header.title.clone(),
        status: decode(Value::String(header.status.clone()))?,
    };
    if !rows.iter().any(|row| {
        row.stage
            .as_ref()
            .is_some_and(|stage| stage.category == "active")
    }) {
        return Err(ApiError::PipelineNotReady);
    }
    let stages = rows
        .into_iter()
        .map(|row| {
            Ok(PipelineBoardColumn {
                stage: stage_body(row.stage.ok_or(ApiError::PipelineNotReady)?.0)?,
                application_count: u64::try_from(row.application_count)
                    .map_err(|_| ApiError::internal("invalid application count"))?,
                matched_count: if filtered {
                    Some(
                        u64::try_from(row.matched_count.unwrap_or_default())
                            .map_err(|_| ApiError::internal("invalid matched count"))?,
                    )
                } else {
                    None
                },
                page: application_page(&state, &scope, row.cards.0, limit, &warned, &fits)?,
            })
        })
        .collect::<Result<_, ApiError>>()?;
    Ok(Json(PipelineBoard {
        job,
        stages,
        events_position,
    }))
}

/// The board's live stream of `text/event-stream` frames (spec §7.10,
/// ADR 0009). It is authorized like the board read, accepts cookie sessions
/// only, and re-checks its authorization every check interval without touching
/// the session.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/pipeline/events", tag = "pipeline",
    operation_id = "getPipelineEvents",
    description = "Stream the board's live events. Requires applications.read. Cookie sessions only: an API key answers 403.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid"), GetPipelineEvents),
    responses(
        (status = 200, description = "The event stream (text/event-stream). Each frame's id is an opaque cursor; the control events are resync, delayed, live, ended and reconnect.", content_type = "text/event-stream", body = String),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden, or an API key.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "pipeline-not-ready.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "too-many-streams, with Retry-After.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_pipeline_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((raw_unit, raw_job)): Path<(String, String)>,
    Query(query): Query<GetPipelineEvents>,
) -> Result<impl axum::response::IntoResponse, ApiError> {
    // The stream is for cookie sessions; a key reads the board by polling it.
    if headers.contains_key(AUTHORIZATION) {
        return Err(ApiError::Forbidden);
    }
    let token = session_token(&headers).ok_or(ApiError::Unauthenticated)?;
    let (session, staff) = sessions::resolve(&state.pool, &token, state.clock.now())
        .await?
        .ok_or(ApiError::Unauthenticated)?;
    let ctx = {
        let license = state.license_status(session.organization_id());
        AuthContext::for_session(session, staff, state.pool.clone(), license).await?
    };
    let unit = Uuid::parse_str(&raw_unit)
        .map(BusinessUnitId::from_uuid)
        .map_err(|_| ApiError::NotFound)?;
    let job = job_id(&raw_job)?;
    let mut tx = ctx.tenant_read_snapshot().await?;
    let unit_row = repo::business_units::get(&mut tx, unit).await?;
    let unit = crate::auth::scope::live_unit(ctx.permissions(), unit_row)?;
    repo::jobs::get(&mut tx, unit.id, job)
        .await?
        .ok_or(ApiError::NotFound)?;
    let stages = repo::pipeline::list_stages(&mut tx, unit.id, job, false).await?;
    tx.commit().await?;
    if !stages.iter().any(|stage| stage.category == "active") {
        return Err(ApiError::PipelineNotReady);
    }
    let session_id = ctx.session_id.ok_or(ApiError::Forbidden)?;
    let user = match ctx.principal {
        Principal::User { user_id, .. } => user_id,
        Principal::ApiKey { .. } => return Err(ApiError::Forbidden),
    };
    // `Last-Event-ID` wins over `after`; a value that does not open starts the
    // stream with a resync, and the answer does not say why.
    let cursor = headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
        .or(query.after);
    let after = cursor.and_then(|cursor| state.live.open(ctx.organization_id, job, &cursor));
    let guard = StreamGuard::new(
        state.pool.clone(),
        token,
        unit.id,
        job,
        state.clock.clone(),
        state.extensions.license.clone(),
    );
    let receiver = live::open_stream(
        &state,
        &state.live,
        guard,
        ctx.organization_id,
        job,
        session_id,
        user,
        after,
    )
    .await?;
    Ok((
        [(
            axum::http::HeaderName::from_static("x-accel-buffering"),
            axum::http::HeaderValue::from_static("no"),
        )],
        Sse::new(receiver),
    ))
}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications", tag = "pipeline",
    operation_id = "listPipelineApplications",
    description = "Read a stage's next page. Requires applications.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid"), ListPipelineApplications, PipelineFilters),
    responses(
        (status = 200, description = "Success.", body = PipelineApplicationPage),
        (status = 400, description = "Malformed cursor or query.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid limit or filters, search.too_short, or search.unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]

pub async fn list_pipeline_applications(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_job)): Path<(String, String)>,
    Query(query): Query<ListPipelineApplications>,
) -> Result<Json<PipelineApplicationPage>, ApiError> {
    let job = job_id(&raw_job)?;
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::ApplicationsRead)?;
    let limit = page_limit(query.limit.as_deref(), "/limit")?;
    let filters = search_filters(&state, &scope, query.filters)?;
    let cursor = query
        .cursor
        .as_deref()
        .map(|text| repo::applications::Cursor::decode(text).ok_or(ApiError::MalformedRequest))
        .transpose()?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let cards = if filters.is_empty() {
        repo::applications::column_page(&mut tx, unit, job, query.stage_id, cursor, limit + 1)
            .await?
    } else {
        match repo::applications::column_page_filtered(
            &mut tx,
            unit,
            job,
            query.stage_id,
            cursor,
            limit + 1,
            &filters,
        )
        .await?
        {
            repo::applications::Searched::Found(cards) => cards,
            repo::applications::Searched::TermTooShort => return Err(search_too_short()),
        }
    }
    .ok_or(ApiError::NotFound)?;
    let warned = warned(&mut tx, &state, unit, &cards).await?;
    let shown: Vec<Uuid> = cards.iter().map(|card| card.id).collect();
    let fits = Fits::read(&mut tx, &state, unit, &shown).await?;
    tx.commit().await?;
    Ok(Json(application_page(
        &state, &scope, cards, limit, &warned, &fits,
    )?))
}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/applications/{application_id}", tag = "pipeline",
    operation_id = "getPipelineApplication",
    description = "Read an application and its history. Requires applications.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = PipelineApplication),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]

pub async fn get_pipeline_application(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_application)): Path<(String, String)>,
) -> Result<Json<PipelineApplication>, ApiError> {
    let application = Uuid::parse_str(&raw_application)
        .map(ApplicationId::from_uuid)
        .map_err(|_| ApiError::NotFound)?;
    scope
        .ctx
        .require_in(scope.business_unit.id, UnitPermission::ApplicationsRead)?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let body = application_body(&mut tx, &state, &scope, application).await?;
    tx.commit().await?;
    Ok(Json(body))
}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/applications", tag = "pipeline",
    operation_id = "listCandidateApplications",
    description = "Read a candidate's applications. Requires applications.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("candidate_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = CandidateApplications),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]

pub async fn list_candidate_applications(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_candidate)): Path<(String, String)>,
) -> Result<Json<CandidateApplications>, ApiError> {
    let candidate =
        CandidateId::from_uuid(Uuid::parse_str(&raw_candidate).map_err(|_| ApiError::NotFound)?);
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::ApplicationsRead)?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let applications = applications_of(&mut tx, &state, &scope, candidate).await?;
    tx.commit().await?;
    Ok(Json(applications))
}

/// What `listCandidateApplications` answers, read in `tx`. The caller has checked
/// `applications.read`.
pub(crate) async fn applications_of(
    tx: &mut TenantTx,
    state: &AppState,
    scope: &BusinessUnitScope,
    candidate: CandidateId,
) -> Result<CandidateApplications, ApiError> {
    let unit = scope.business_unit.id;
    repo::candidates::get(tx, unit, candidate)
        .await?
        .ok_or(ApiError::NotFound)?;
    let cards = repo::applications::for_candidate(tx, unit, candidate).await?;
    let warned = warned(tx, state, unit, &cards).await?;
    let shown: Vec<Uuid> = cards.iter().map(|card| card.id).collect();
    let fits = Fits::read(tx, state, unit, &shown).await?;
    let items = cards
        .into_iter()
        .map(|card| card_body(state, scope, card, &warned, &fits))
        .collect::<Result<_, _>>()?;
    Ok(CandidateApplications { items })
}

fn live_offers(held: Vec<(ApplicationId, JobOfferId)>) -> Vec<LiveOfferApplication> {
    held.into_iter()
        .map(|(application, offer)| LiveOfferApplication {
            application_id: application.as_uuid(),
            offer_id: offer.as_uuid(),
        })
        .collect()
}

pub(crate) fn bulk_stage_conflict(
    stale: Vec<applications::StaleMove>,
    held: Vec<(ApplicationId, JobOfferId)>,
) -> ApiError {
    ApiError::BulkStageConflict {
        items: stale
            .into_iter()
            .map(|item| StalePipelineApplication {
                application_id: item.application.as_uuid(),
                current_stage_id: item.current_stage.as_uuid(),
                revision: item.revision,
            })
            .collect(),
        offers: (!held.is_empty()).then(|| live_offers(held)),
    }
}

pub(crate) fn bulk_move_error(
    error: ApplicationError,
    lock_timeout: std::time::Duration,
) -> ApiError {
    match error {
        ApplicationError::Stale(stale) => bulk_stage_conflict(stale, Vec::new()),
        ApplicationError::OfferLive(held) => ApiError::BulkOfferLive {
            items: live_offers(held),
        },
        error => application_error(error, lock_timeout),
    }
}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/move-stage", tag = "pipeline",
    operation_id = "movePipelineApplication",
    description = "Move one application. Requires applications.manage. An API key never moves an application into or out of a stage of category rejected or hired: 422 validation-failed, code gate-required.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    request_body = MovePipelineApplication,
    responses(
        (status = 200, description = "Success.", body = PipelineApplication),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "stage-conflict with current_stage_id, or pipeline-conflict.", body = PipelineMoveConflict, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "The target belongs to a different job or equals the source stage, or gate-required: an API key named a rejected or hired stage.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]

pub async fn move_pipeline_application(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_application)): Path<(String, String)>,
    ApiJson(request): ApiJson<MovePipelineApplication>,
) -> Result<Json<PipelineApplication>, ApiError> {
    let application = Uuid::parse_str(&raw_application)
        .map(ApplicationId::from_uuid)
        .map_err(|_| ApiError::NotFound)?;
    let trace_id = trace_id(&request_id);
    let decisions = DecisionStages::Open;
    move_one(&state, &scope, application, request, decisions, trace_id)
        .await
        .map(Json)
}

/// Whether the route lets a move enter or leave a stage of category `rejected` or `hired`. An
/// API key never may, whatever the route says (pipeline spec §7.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecisionStages {
    /// The REST route: a person with a session decides.
    Open,
    /// `/mcp`, with a key or from the playground (MCP spec §6.3): the person decides in Veytor.
    Closed,
}

/// `422 gate-required` when the move goes into or out of a decision stage, with one error for the
/// destination and one for each pointer of `from`. The move itself refuses a `from` stage that is
/// no longer the current one, under the application's row lock, so the named stages are enough.
async fn refuse_decision_stages(
    tx: &mut TenantTx,
    state: &AppState,
    unit: BusinessUnitId,
    to: Uuid,
    from: &[(String, Uuid)],
) -> Result<(), ApiError> {
    let stages: Vec<Uuid> = std::iter::once(to)
        .chain(from.iter().map(|(_, stage)| *stage))
        .collect();
    let decided = repo::applications::decision_stages(tx, unit, &stages)
        .await
        .map_err(|error| database_error(error, state.lock_timeout))?;
    if decided.is_empty() {
        return Ok(());
    }
    let into = decided.contains(&to).then(|| {
        FieldError::with_code(
            "/to_stage_id",
            "gate-required",
            "Only a person in Veytor moves an application into this stage.",
        )
    });
    let out_of = from
        .iter()
        .filter(|(_, stage)| decided.contains(stage))
        .map(|(pointer, _)| {
            FieldError::with_code(
                pointer.clone(),
                "gate-required",
                "Only a person in Veytor moves an application out of this stage.",
            )
        });
    Err(ApiError::Validation(
        into.into_iter().chain(out_of).collect(),
    ))
}

/// The single move, for the REST route and `ats_move_application_stage` (ADR 0020 B2).
pub(crate) async fn move_one(
    state: &AppState,
    scope: &BusinessUnitScope,
    application: ApplicationId,
    request: MovePipelineApplication,
    decisions: DecisionStages,
    trace_id: &str,
) -> Result<PipelineApplication, ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::ApplicationsManage)?;
    let queue = state.stage_entry_queue().await?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let to_stage = PipelineStageId::from_uuid(request.to_stage_id);
    let from_stage = PipelineStageId::from_uuid(request.from_stage_id);
    if decisions == DecisionStages::Closed || scope.ctx.is_api_key() {
        let from = [("/from_stage_id".to_owned(), request.from_stage_id)];
        refuse_decision_stages(&mut tx, state, unit, request.to_stage_id, &from).await?;
    }
    let input = Move {
        job: None,
        to_stage,
        items: vec![MoveItem {
            application,
            from_stage,
            expected_revision: request.expected_revision,
        }],
        moved_by: created_by(&scope.ctx).into(),
        trace_id: TraceId::parse(trace_id),
        at: state.clock.now(),
        candidate_message_provenance: None,
    };
    applications::move_stage_audited(&mut tx, unit, input, scope.ctx.actor(), queue)
        .await
        .map_err(|error| application_error(error, state.lock_timeout))?;
    let body = application_body(&mut tx, state, scope, application).await?;
    // A poller may see the committed move before the COMMIT response arrives.
    // Include the commit round trip conservatively, logging only successful writes.
    let commit_started_us = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros();
    tx.commit().await.map_err(ApiError::commit_failed)?;
    tracing::debug!(target: "pipeline_commit", %commit_started_us, "move committed");
    state.live.notify_poll();
    Ok(body)
}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications/move-stage", tag = "pipeline",
    operation_id = "movePipelineApplications",
    description = "Move applications in one transaction. Requires applications.manage. An API key never moves an application into or out of a stage of category rejected or hired: 422 validation-failed, code gate-required. One such item refuses the whole request.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid")),
    request_body = MovePipelineApplications,
    responses(
        (status = 200, description = "Success.", body = BulkStageMove),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "stage-conflict with each stale application_id and current_stage_id, or pipeline-conflict.", body = BulkPipelineMoveConflict, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid or duplicate items, a target or application from another job, or gate-required: an API key named a rejected or hired stage.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]

pub async fn move_pipeline_applications(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_job)): Path<(String, String)>,
    ApiJson(request): ApiJson<MovePipelineApplications>,
) -> Result<Json<BulkStageMove>, ApiError> {
    let job = job_id(&raw_job)?;
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::ApplicationsManage)?;
    let queue = state.stage_entry_queue().await?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    if scope.ctx.is_api_key() {
        let from: Vec<(String, Uuid)> = request
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| (format!("/items/{index}/from_stage_id"), item.from_stage_id))
            .collect();
        refuse_decision_stages(&mut tx, &state, unit, request.to_stage_id, &from).await?;
    }
    let input = Move {
        job: Some(job),
        to_stage: PipelineStageId::from_uuid(request.to_stage_id),
        items: request
            .items
            .into_iter()
            .map(|item| MoveItem {
                application: ApplicationId::from_uuid(item.application_id),
                from_stage: PipelineStageId::from_uuid(item.from_stage_id),
                expected_revision: item.expected_revision,
            })
            .collect(),
        moved_by: created_by(&scope.ctx).into(),
        trace_id: TraceId::parse(trace_id(&request_id)),
        at: state.clock.now(),
        candidate_message_provenance: None,
    };
    let moved = applications::move_stage(&mut tx, unit, input, queue)
        .await
        .map_err(|error| bulk_move_error(error, state.lock_timeout))?;
    let applications: Vec<Uuid> = moved
        .applications
        .iter()
        .map(|application| application.as_uuid())
        .collect();
    let items = application_bodies(&mut tx, &state, &scope, &applications).await?;
    let bulk_move_id = moved
        .bulk_move
        .ok_or_else(|| ApiError::internal("bulk move has no ID"))?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    state.live.notify_poll();
    Ok(Json(BulkStageMove {
        bulk_move_id,
        items,
    }))
}
