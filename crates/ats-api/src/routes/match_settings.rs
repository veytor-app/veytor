//! A job's match settings and its ranked list (resume matching spec §§6.6, 6.8, 7.5, 7.6).

use std::time::Duration;

use crate::error::Query;
use ats_core::ai::EmbeddingSupport;
use ats_core::ai::LlmError;
use ats_core::auth::permissions::UnitPermission;
use ats_core::calibration::rescore;
use ats_core::db::DbError;
use ats_core::extensions::pii::PiiField;
use ats_core::fit::ranking::{
    self, RankCursor, RankedCandidate, Ranking, RankingQuery, UnscoredReason,
};
use ats_core::fit::read::Standing;
use ats_core::fit::score::{SIMILARITY_CEILING, SIMILARITY_FLOOR};
use ats_core::fit::settings::{self, SettingsIssue};
use ats_core::fit::{MatchSettings, MatchWeights, SeniorityLevel};
use ats_core::messaging::guard::{self, Caller, GuardError};
use ats_core::privacy::audit::{AuditEvent, NewAuditEntry, Subject, TraceId};
use ats_core::repo;
use axum::extract::{Path, State};
use axum::{Extension, Json};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{BusinessUnitScope, scope};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::pipeline_contract::PipelineCandidate;
use crate::request_id::RequestId;
use crate::resume_matching_contract::{
    FitReason, JobMatchSettings, JobRanking, MatchSettings as MatchSettingsBody,
    MatchSettingsUpdate, MatchWeightsBody, RankedApplication, SeniorityLevelYears,
    SimilarityBounds, UnscoredApplication,
};
use crate::routes::auth::trace_id;
use crate::routes::fit;
use crate::routes::jobs::{job_id, require_manage};

const DEFAULT_LIMIT: u16 = 50;
const MAX_LIMIT: u16 = 100;
/// The longest a statement of one ranking read may hold its pool connection.
pub(crate) const RANKING_STATEMENT_TIMEOUT: Duration = Duration::from_secs(5);
const RANKING_RETRY_AFTER: Duration = Duration::from_secs(5);

/// A stored value in its wire type: both serialize the same names.
fn wire<T: serde::Serialize, U: DeserializeOwned>(value: T) -> Result<U, ApiError> {
    serde_json::to_value(value)
        .and_then(serde_json::from_value)
        .map_err(|error| ApiError::Internal(Box::new(error)))
}

fn ranking_error(error: DbError) -> ApiError {
    match error {
        DbError::BudgetExceeded => {
            tracing::warn!("a ranking statement passed its time limit");
            ApiError::lock_timeout(RANKING_RETRY_AFTER)
        }
        error => error.into(),
    }
}

fn refused(issue: SettingsIssue) -> ApiError {
    let message = match issue {
        SettingsIssue::Weights => "Choose three weights from 0 to 100 that sum to 100.",
        SettingsIssue::RecencyWindow => "Choose a window from 12 to 60 months.",
        SettingsIssue::NoActiveComponent => "Give a weight to a component the score uses.",
    };
    ApiError::Validation(vec![FieldError::with_code(
        issue.pointer(),
        issue.code(),
        message,
    )])
}

/// The settings as an audit entry states them.
fn audited(settings: MatchSettings, visible: bool) -> Result<serde_json::Value, ApiError> {
    let mut body: MatchSettingsBody = wire(settings)?;
    body.candidate_explanation_visible = Some(visible);
    wire(body)
}

fn settings_body(
    stored: MatchSettings,
    candidate_explanation_visible: bool,
    version: i32,
) -> Result<JobMatchSettings, ApiError> {
    Ok(JobMatchSettings {
        weights: weights_body(stored.weights),
        recency_window_months: stored.recency_window_months,
        seniority_level: stored.seniority_level.map(wire).transpose()?,
        similarity: SimilarityBounds {
            floor: SIMILARITY_FLOOR,
            ceiling: SIMILARITY_CEILING,
        },
        seniority_levels: SeniorityLevel::ALL
            .iter()
            .map(|level| {
                Ok(SeniorityLevelYears {
                    level: wire(level)?,
                    min_years: u8::try_from(level.min_years()).unwrap_or(u8::MAX),
                })
            })
            .collect::<Result<_, ApiError>>()?,
        candidate_explanation_visible,
        version,
    })
}

fn weights_body(weights: MatchWeights) -> MatchWeightsBody {
    MatchWeightsBody {
        overall_skill: weights.overall_skill,
        recent_skill: weights.recent_skill,
        seniority: weights.seniority,
    }
}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/match-settings", tag = "jobs",
    operation_id = "getMatchSettings",
    description = "The job's match settings. Requires jobs.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = JobMatchSettings),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_match_settings(
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
) -> Result<Json<JobMatchSettings>, ApiError> {
    let id = job_id(&raw_id)?;
    let unit = scope.business_unit.id;
    let mut tx = scope.ctx.tenant_tx().await?;
    let (stored, version) = settings::stored_versioned(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    let visible = settings::candidate_visible(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    scope.ctx.require_in(unit, UnitPermission::JobsRead)?;
    tx.commit().await?;
    Ok(Json(settings_body(stored, visible, version)?))
}

#[utoipa::path(
    put, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/match-settings", tag = "jobs",
    operation_id = "updateMatchSettings",
    description = "Replace the job's match settings. A change to the scoring settings scores its applications again, and is refused when expected_version is no longer the stored version; candidate_explanation_visible alone does not, and stays as stored when left out. Requires jobs.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid")),
    request_body = MatchSettingsUpdate,
    responses(
        (status = 200, description = "Success.", body = JobMatchSettings),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "`match-settings-changed`. Nothing was stored.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn update_match_settings(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    ApiJson(request): ApiJson<MatchSettingsUpdate>,
) -> Result<Json<JobMatchSettings>, ApiError> {
    let id = job_id(&raw_id)?;
    let unit = scope.business_unit.id;
    // A caller who may not change the job is refused without waiting for its row lock.
    let mut read = scope.ctx.tenant_tx().await?;
    require_manage(&mut read, &scope, id).await?;
    drop(read);
    let new = MatchSettings {
        weights: MatchWeights {
            overall_skill: request.weights.overall_skill,
            recent_skill: request.weights.recent_skill,
            seniority: request.weights.seniority,
        },
        recency_window_months: request.recency_window_months,
        seniority_level: request.seniority_level.map(wire).transpose()?,
    };
    new.validate().map_err(refused)?;
    if request.expected_version.is_some_and(|version| version < 1) {
        return Err(ApiError::Validation(vec![FieldError::new(
            "/expected_version",
            "Send the version you read, which is at least one.",
        )]));
    }
    let queue = state.resume_queue().await?;

    let ctx = &scope.ctx;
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
    let failed = |error| match error {
        GuardError::Unauthenticated => ApiError::Unauthenticated,
        GuardError::Db(DbError::LockTimeout) => ApiError::lock_timeout(state.lock_timeout),
        GuardError::Db(error) => error.into(),
    };
    let mut tx = ctx.guarded_tx(state.lock_timeout).await?;
    repo::organizations::lock(&mut tx)
        .await
        .map_err(|e| failed(e.into()))?;
    // Every change to a job's data locks the job's row first (ADR 0005 §1).
    repo::jobs::get_for_no_key_update(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    let checked = guard::recheck(&mut tx, caller, state.clock.as_ref())
        .await
        .map_err(failed)?;
    let current_unit = repo::business_units::get(&mut tx, unit).await?;
    scope::resolve(&checked.permissions, current_unit)?;
    checked
        .permissions
        .require_in(unit, UnitPermission::JobsManage)?;
    let (old, mut version) = settings::stored_versioned(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    // A save that changes nothing is never stale: a resend after a lost answer succeeds.
    if old != new
        && request
            .expected_version
            .is_some_and(|expected| expected != version)
    {
        return Err(ApiError::MatchSettingsChanged);
    }
    let was_visible = settings::candidate_visible(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    let visible = request.candidate_explanation_visible.unwrap_or(was_visible);
    if old != new {
        version = settings::save(&mut tx, unit, id, &new).await?;
        rescore::start_settings_run(queue, &mut tx, unit, id, version, checked.now).await?;
    }
    if visible != was_visible {
        settings::set_candidate_visible(&mut tx, unit, id, visible).await?;
    }
    if old != new || visible != was_visible {
        repo::audit_logs::append(
            &mut tx,
            &NewAuditEntry {
                business_unit_id: Some(unit),
                actor: ctx.actor(),
                subject: Subject::Job(id),
                event: AuditEvent::JobMatchSettingsUpdated {
                    job_id: id,
                    old: audited(old, was_visible)?,
                    new: audited(new, visible)?,
                },
                trace_id: TraceId::parse(trace_id(&request_id)),
                occurred_at: checked.now,
            },
        )
        .await?;
    }
    tx.commit().await?;
    Ok(Json(settings_body(new, visible, version)?))
}

#[derive(Deserialize)]
pub struct RankingParams {
    weights: Option<String>,
    stage_id: Option<String>,
    cursor: Option<String>,
    not_scored_cursor: Option<String>,
    limit: Option<String>,
}

fn ranking_query(params: &RankingParams) -> Result<RankingQuery, ApiError> {
    let id = |text: &Option<String>| {
        text.as_deref()
            .map(|text| Uuid::parse_str(text).map_err(|_| ApiError::MalformedQuery))
            .transpose()
    };
    let weights = params
        .weights
        .as_deref()
        .map(|text| {
            let mut parts = text.split(',').map(str::parse::<u8>);
            match (parts.next(), parts.next(), parts.next(), parts.next()) {
                (Some(Ok(overall_skill)), Some(Ok(recent_skill)), Some(Ok(seniority)), None) => {
                    Ok(MatchWeights {
                        overall_skill,
                        recent_skill,
                        seniority,
                    })
                }
                _ => Err(refused(SettingsIssue::Weights)),
            }
        })
        .transpose()?;
    let limit = match params.limit.as_deref() {
        None => DEFAULT_LIMIT,
        Some(text) => text
            .parse::<u16>()
            .ok()
            .filter(|limit| (1..=MAX_LIMIT).contains(limit))
            .ok_or_else(|| {
                ApiError::Validation(vec![FieldError::new(
                    "/limit",
                    "Choose a page size from one to 100.",
                )])
            })?,
    };
    Ok(RankingQuery {
        weights,
        stage: id(&params.stage_id)?,
        cursor: params
            .cursor
            .as_deref()
            .map(|text| RankCursor::decode(text).ok_or(ApiError::MalformedQuery))
            .transpose()?,
        not_scored_cursor: id(&params.not_scored_cursor)?,
        limit,
    })
}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/ranking", tag = "jobs",
    operation_id = "getJobRanking",
    description = "The job's applications ranked by score, with those not scored listed apart. `weights` previews a ranking and stores nothing. Requires applications.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid"), ("weights" = Option<String>, Query, description = "Preview weights `overall,recent,seniority`. Stores nothing."), ("stage_id" = Option<String>, Query, format = "uuid"), ("cursor" = Option<String>, Query), ("not_scored_cursor" = Option<String>, Query), ("limit" = Option<i32>, Query, minimum = 1, maximum = 100, description = "50 when absent.")),
    responses(
        (status = 200, description = "Success.", body = JobRanking),
        (status = 400, description = "Malformed cursor or identifier.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid preview weights or page size.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "The ranking could not be read in time; retry.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn get_job_ranking(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    Query(params): Query<RankingParams>,
) -> Result<Json<JobRanking>, ApiError> {
    let id = job_id(&raw_id)?;
    let unit = scope.business_unit.id;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    tx.limit_statements(state.ranking_statement_timeout).await?;
    // A job outside the unit is not found, whatever the caller may do in the unit.
    settings::stored(&mut tx, unit, id)
        .await
        .map_err(ranking_error)?
        .ok_or(ApiError::NotFound)?;
    scope
        .ctx
        .require_in(unit, UnitPermission::ApplicationsRead)?;
    let query = ranking_query(&params)?;
    let support = match &state.llm_gateway {
        Some(gateway) => gateway
            .embedding_support(&mut tx, false)
            .await
            .map_err(|error| match error {
                LlmError::Storage(error) => ranking_error(error),
                error => ApiError::Internal(Box::new(error)),
            })?,
        None => EmbeddingSupport::NotConfigured,
    };
    let ranked = ranking::ranking(
        &mut tx,
        &state.digest_keys,
        &support,
        unit,
        id,
        &query,
        state.clock.now(),
    )
    .await
    .map_err(ranking_error)?
    .ok_or(ApiError::NotFound)?
    .map_err(refused)?;
    tx.commit().await?;
    Ok(Json(ranking_body(
        &state,
        &scope,
        ranked,
        query.weights.is_some(),
    )?))
}

fn ranking_body(
    state: &AppState,
    scope: &BusinessUnitScope,
    ranked: Ranking,
    preview: bool,
) -> Result<JobRanking, ApiError> {
    let masker = state.extensions.pii_masker.as_ref();
    let viewer = scope.ctx.viewer();
    let unit = scope.business_unit.id;
    let candidate = |candidate: RankedCandidate| {
        let mask = |field, text: Option<String>| {
            if candidate.anonymized {
                return None;
            }
            text.and_then(|text| masker.mask(viewer, unit, field, &text).into_option())
        };
        PipelineCandidate {
            id: candidate.id,
            full_name: mask(PiiField::FullName, candidate.full_name),
            email: mask(PiiField::Email, candidate.email),
            anonymized: candidate.anonymized,
        }
    };
    let settings = ranked.settings;
    Ok(JobRanking {
        settings: MatchSettingsBody {
            weights: weights_body(settings.weights),
            recency_window_months: settings.recency_window_months,
            seniority_level: settings.seniority_level.map(wire).transpose()?,
            candidate_explanation_visible: None,
        },
        preview,
        items: ranked
            .items
            .into_iter()
            .map(|row| RankedApplication {
                application_id: row.application,
                candidate: candidate(row.candidate),
                stage_id: row.stage,
                fit: fit::summary(Standing::Scored {
                    score_halves: row.score_halves,
                    tier: row.tier,
                }),
            })
            .collect(),
        not_scored: ranked
            .not_scored
            .into_iter()
            .map(|row| UnscoredApplication {
                application_id: row.application,
                candidate: candidate(row.candidate),
                stage_id: row.stage,
                reason: match row.reason {
                    UnscoredReason::Standing(reason) => fit::reason(reason),
                    UnscoredReason::NoActiveComponent => FitReason::NoActiveComponent,
                },
            })
            .collect(),
        pending_count: ranked.pending_count,
        next_cursor: ranked.next_cursor.map(|cursor| cursor.encode()),
        not_scored_next_cursor: ranked.not_scored_next_cursor.map(|id| id.to_string()),
    })
}
