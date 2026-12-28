//! The staff operations of rediscovery (talent pool search spec §7.5). Each needs a user
//! session and `candidates.pii.read`, so that membership in a job's list tells nothing about where
//! a person lives to a caller who may not read it. `ats_core::talent::rediscovery` runs them.

use axum::Json;
use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use jiff::Timestamp;
use serde::de::value::{Error as ValueError, StrDeserializer};
use serde::{Deserialize, de::IntoDeserializer as _};
use uuid::Uuid;

use ats_core::auth::permissions::UnitPermission;
use ats_core::db::DbError;
use ats_core::extensions::pii::PiiField;
use ats_core::ids::{JobId, RediscoverySuggestionId, UserId};
use ats_core::privacy::audit::TraceId;
use ats_core::talent::page::StoredJustification;
use ats_core::talent::rediscovery::{
    self, Add, AddPlan as Plan, ListedRun, ListedSuggestion, PlanOutcome, StaffError,
};

use crate::app::AppState;
use crate::auth::BusinessUnitScope;
use crate::error::{ApiError, ApiJson, ProblemDetails};
use crate::pipeline_contract::{PipelineApplication, PipelineAutomationType};
use crate::request_id::RequestId;
use crate::resume_matching_contract::DistanceUnit;
use crate::routes::auth::trace_id;
use crate::routes::masking::PersonMasker;
use crate::routes::pipeline::{application_body, application_error};
use crate::routes::talent_pool::contact;
use crate::talent_pool_contract::{
    AddPlan, AddPlanAutomation, AddPlanOutcome, AddPlanStage, AddRediscoverySuggestion,
    JobRediscovery, MatchJustification, RediscoveryAddConflict, RediscoverySourceChannel,
    RediscoverySuggestion, RediscoverySuggestionStatus, TalentDistance, TalentMatchedSkill,
    TalentPreferenceMatch, TalentPreferences, TalentRediscoveryRun, TalentSemanticMatch,
    TalentTextMatch,
};

/// The unit's `applications.*` permission of the operation, and `candidates.pii.read`, for a user.
fn authorize(scope: &BusinessUnitScope, permission: UnitPermission) -> Result<UserId, ApiError> {
    let user = scope.ctx.session().ok_or(ApiError::Forbidden)?.user_id();
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, permission)?;
    scope
        .ctx
        .require_in(unit, UnitPermission::CandidatesPiiRead)?;
    Ok(user)
}

fn masker<'a>(state: &'a AppState, scope: &'a BusinessUnitScope) -> PersonMasker<'a> {
    PersonMasker {
        masker: state.extensions.pii_masker.as_ref(),
        viewer: scope.ctx.viewer(),
        business_unit: scope.business_unit.id,
    }
}

fn suggestion_id(raw: &str) -> Result<RediscoverySuggestionId, ApiError> {
    Uuid::parse_str(raw)
        .map(RediscoverySuggestionId::from_uuid)
        .map_err(|_| ApiError::NotFound)
}

fn failure(error: StaffError, state: &AppState) -> ApiError {
    match error {
        StaffError::NotFound => ApiError::NotFound,
        StaffError::Anonymized => ApiError::CandidateAnonymized,
        StaffError::Conflict => ApiError::Conflict {
            detail: "This suggestion can no longer be decided. Refresh the job's suggestions.",
        },
        StaffError::ConsentRequired(purpose) => ApiError::ConsentRequired { purpose },
        StaffError::PlanChanged(current) => match plan_body(*current) {
            Ok(plan) => ApiError::AddPlanChanged {
                plan: Box::new(plan),
            },
            Err(error) => error,
        },
        StaffError::Intake(error) => application_error(error, state.lock_timeout),
        StaffError::Database(DbError::LockTimeout | DbError::BudgetExceeded) => {
            ApiError::lock_timeout(state.lock_timeout)
        }
        StaffError::Database(error) => error.into(),
    }
}

/// A stored or derived name as its contract enum.
fn named<'a, T: Deserialize<'a>>(name: &'a str) -> Result<T, ApiError> {
    let name: StrDeserializer<'a, ValueError> = name.into_deserializer();
    T::deserialize(name).map_err(|_| ApiError::internal("an unknown rediscovery value"))
}

fn run_body(run: ListedRun) -> Result<TalentRediscoveryRun, ApiError> {
    Ok(TalentRediscoveryRun {
        id: run.id,
        trigger: named(&run.trigger)?,
        status: named(&run.status)?,
        semantic: run.semantic.as_deref().map(named).transpose()?,
        failure_code: run.failure_code.as_deref().map(named).transpose()?,
        created_at: run.created_at.to_string(),
        completed_at: run.completed_at.map(|at: Timestamp| at.to_string()),
    })
}

/// The stored justification as the caller may see it (spec §7.4): a viewer who may not see where
/// a candidate lives gets no skills and no distance.
fn justification_body(
    masker: &PersonMasker<'_>,
    stored: StoredJustification,
) -> Result<MatchJustification, ApiError> {
    let restricted = !masker.reveals(PiiField::PostalAddress);
    let preferences_hidden = !masker.reveals(PiiField::JobPreferences);
    let masked_fields = [
        ("matched_skills", restricted),
        ("distance", restricted),
        ("preferences", preferences_hidden),
    ]
    .into_iter()
    .filter(|(_, hidden)| *hidden)
    .map(|(member, _)| member.to_owned())
    .collect();
    let stated = |value: &str| {
        if value == "match" {
            TalentPreferenceMatch::Match
        } else {
            TalentPreferenceMatch::NotStated
        }
    };
    let distance = stored
        .distance
        .filter(|_| !restricted)
        .map(|shown| {
            Ok::<_, ApiError>(TalentDistance {
                value: shown.value,
                unit: named::<DistanceUnit>(&shown.unit)?,
            })
        })
        .transpose()?;
    Ok(MatchJustification {
        semantic: stored.semantic.map(|s| TalentSemanticMatch {
            rank: s.rank,
            similarity: s.similarity,
        }),
        text: stored.text.map(|t| TalentTextMatch { rank: t.rank }),
        matched_skills: (!restricted).then(|| {
            stored
                .matched_skills
                .into_iter()
                .map(|m| TalentMatchedSkill {
                    chip: m.chip,
                    skill: m.skill,
                    last_used: m.last_used,
                })
                .collect()
        }),
        experience_years: stored.experience_years,
        distance,
        preferences: stored.preferences.filter(|_| !preferences_hidden).map(|p| {
            TalentPreferences {
                pay: stated(&p.pay),
                contract_type: stated(&p.contract_type),
            }
        }),
        masked_fields,
    })
}

fn suggestion_body(
    masker: &PersonMasker<'_>,
    found: ListedSuggestion,
    status: RediscoverySuggestionStatus,
) -> Result<RediscoverySuggestion, ApiError> {
    Ok(RediscoverySuggestion {
        id: found.id.as_uuid(),
        job_id: found.job_id.as_uuid(),
        candidate: contact(masker, found.candidate_id, found.contact),
        source_channel: RediscoverySourceChannel::TalentRediscovery,
        rank: found.rank,
        status,
        justification: justification_body(masker, found.justification)?,
        created_at: found.created_at.to_string(),
    })
}

fn plan_body(plan: Plan) -> Result<AddPlan, ApiError> {
    Ok(AddPlan {
        stage: AddPlanStage {
            id: plan.stage_id,
            name: plan.stage_name,
        },
        automations: plan
            .automations
            .into_iter()
            .map(|automation| {
                Ok(AddPlanAutomation {
                    id: automation.id,
                    kind: named::<PipelineAutomationType>(automation.kind)?,
                    outcome: match automation.outcome {
                        PlanOutcome::Runs => AddPlanOutcome::Runs,
                        PlanOutcome::UnavailableNoEmail => AddPlanOutcome::UnavailableNoEmail,
                    },
                })
            })
            .collect::<Result<_, ApiError>>()?,
        plan_token: plan.plan_token,
    })
}

/// The job's latest rediscovery run and the people it suggests.
///
/// Lists the suggestions of the job's current run that are still `suggested`, whose candidate has
/// no application to the job, and whose two consents are the ones they were made under, ranked
/// `1…n`. Needs a user session, `applications.read`, and `candidates.pii.read` in the unit.
#[utoipa::path(
    get,
    path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/rediscovery",
    tag = "talent-pool",
    operation_id = "getJobRediscovery",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The run and its listed suggestions.", body = JobRediscovery),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: an API key, or a missing permission.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_job_rediscovery(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_job)): Path<(String, String)>,
) -> Result<Json<JobRediscovery>, ApiError> {
    authorize(&scope, UnitPermission::ApplicationsRead)?;
    let job = Uuid::parse_str(&raw_job)
        .map(JobId::from_uuid)
        .map_err(|_| ApiError::NotFound)?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let found = rediscovery::list(&mut tx, scope.business_unit.id, job, state.clock.now())
        .await
        .map_err(|error| failure(error, &state))?;
    let masker = masker(&state, &scope);
    let body = JobRediscovery {
        run: found.run.map(run_body).transpose()?,
        items: found
            .suggestions
            .into_iter()
            .map(|found| suggestion_body(&masker, found, RediscoverySuggestionStatus::Suggested))
            .collect::<Result<_, _>>()?,
    };
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(body))
}

/// What adding a suggested person would do now.
///
/// Needs a user session, `applications.manage`, and `candidates.pii.read` in the unit.
#[utoipa::path(
    get,
    path = "/v1/business-units/{business_unit_id}/rediscovery-suggestions/{suggestion_id}/add-plan",
    tag = "talent-pool",
    operation_id = "getRediscoveryAddPlan",
    params(("business_unit_id" = String, Path, format = "uuid"), ("suggestion_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The plan.", body = AddPlan),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: an API key, or a missing permission.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "not-found: also when a consent the suggestion was made under is no longer the active one.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "conflict (not `suggested`, or not of the job's current run), job-state-conflict, or pipeline-not-ready.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_rediscovery_add_plan(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<Json<AddPlan>, ApiError> {
    let user = authorize(&scope, UnitPermission::ApplicationsManage)?;
    let id = suggestion_id(&raw)?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let plan = rediscovery::add_plan(&mut tx, scope.business_unit.id, id, user, state.clock.now())
        .await
        .map_err(|error| failure(error, &state))?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(plan_body(plan)?))
}

/// Adds a suggested person to the job's pipeline.
///
/// Creates the application in the first active stage with source `talent_rediscovery`, only as
/// the confirmed plan said. Needs a user session, `applications.manage`, and
/// `candidates.pii.read` in the unit.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/rediscovery-suggestions/{suggestion_id}/add",
    tag = "talent-pool",
    operation_id = "addRediscoverySuggestion",
    params(("business_unit_id" = String, Path, format = "uuid"), ("suggestion_id" = String, Path, format = "uuid")),
    request_body = AddRediscoverySuggestion,
    responses(
        (status = 201, description = "Created.", body = PipelineApplication),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: an API key, or a missing permission.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "add-plan-changed with the current add_plan, application-exists with the existing application_id, conflict, consent-required, job-state-conflict, or pipeline-not-ready.", body = RediscoveryAddConflict, content_type = "application/problem+json"),
        (status = 410, description = "candidate-anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid input.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn add_rediscovery_suggestion(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
    ApiJson(request): ApiJson<AddRediscoverySuggestion>,
) -> Result<(StatusCode, Json<PipelineApplication>), ApiError> {
    let user = authorize(&scope, UnitPermission::ApplicationsManage)?;
    let id = suggestion_id(&raw)?;
    let queue = state.stage_entry_queue().await?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let application = rediscovery::add(
        &mut tx,
        scope.business_unit.id,
        Add {
            suggestion: id,
            actor: user,
            plan_token: &request.plan_token,
            trace_id: TraceId::parse(trace_id(&request_id)),
            at: state.clock.now(),
        },
        queue,
    )
    .await
    .map_err(|error| failure(error, &state))?;
    let body = application_body(&mut tx, &state, &scope, application).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    state.live.notify_poll();
    Ok((StatusCode::CREATED, Json(body)))
}

/// Dismisses a suggestion, so that no later run suggests the person for this job again. The one
/// exception: a consent withdrawal deletes the dismissal, so after a new grant a later run can
/// suggest the person again.
///
/// Needs a user session, `applications.manage`, and `candidates.pii.read` in the unit.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/rediscovery-suggestions/{suggestion_id}/dismiss",
    tag = "talent-pool",
    operation_id = "dismissRediscoverySuggestion",
    params(("business_unit_id" = String, Path, format = "uuid"), ("suggestion_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The dismissed suggestion.", body = RediscoverySuggestion),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: an API key, or a missing permission.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "not-found: also when a consent the suggestion was made under is no longer the active one.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "conflict: not `suggested`, or not of the job's current run.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn dismiss_rediscovery_suggestion(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<Json<RediscoverySuggestion>, ApiError> {
    let user = authorize(&scope, UnitPermission::ApplicationsManage)?;
    let id = suggestion_id(&raw)?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let found = rediscovery::dismiss(
        &mut tx,
        scope.business_unit.id,
        id,
        user,
        TraceId::parse(trace_id(&request_id)),
        state.clock.now(),
    )
    .await
    .map_err(|error| failure(error, &state))?;
    let body = suggestion_body(
        &masker(&state, &scope),
        found,
        RediscoverySuggestionStatus::Dismissed,
    )?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(body))
}
