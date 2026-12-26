//! The `fit` member of cards and applications, the fit detail of one application, and the manual
//! evaluation (resume matching spec §7.6).

use std::collections::HashMap;

use ats_core::ai::EmbeddingSupport;
use ats_core::auth::permissions::UnitPermission;
use ats_core::country_packs::Purpose;
use ats_core::extensions::pii::PiiField;
use ats_core::fit::FitTier;
use ats_core::fit::job::{has_resumes, request_evaluation, request_reevaluation, reset_claims};
use ats_core::fit::read::{self, Reason, Standing};
use ats_core::ids::{BusinessUnitId, CandidateId, JobId};
use ats_core::privacy::guard::{ConsentError, require_active_consent};
use ats_core::repo;
use ats_core::tenancy::TenantTx;
use ats_workers::resume_jobs::ResumeQueues;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::BusinessUnitScope;
use crate::error::{ApiError, ProblemDetails};
use crate::resume_matching_contract::{
    FitCriterion, FitEvaluation, FitExplanation, FitReason, FitStatus, FitSubscores, FitSummary,
    FitTierName, MatchSettings,
};
use crate::routes::distance;

/// The `fit` of each application of one response, read in `tx` in a fixed number of queries.
pub(crate) struct Fits(HashMap<Uuid, Standing>);

impl Fits {
    pub(crate) async fn read(
        tx: &mut TenantTx,
        state: &AppState,
        unit: BusinessUnitId,
        applications: &[Uuid],
    ) -> Result<Self, ApiError> {
        let support = if applications.is_empty() {
            EmbeddingSupport::NotConfigured
        } else {
            embedding_support(tx, state).await?
        };
        let standings = read::standings(
            tx,
            &state.digest_keys,
            &support,
            unit,
            applications,
            state.clock.now(),
        )
        .await?;
        Ok(Self(standings))
    }

    /// An application with no standing is of an anonymized candidate, who consents to nothing.
    pub(crate) fn of(&self, application: Uuid) -> FitSummary {
        summary(
            self.0
                .get(&application)
                .copied()
                .unwrap_or(Standing::NotScored(Reason::NoConsent)),
        )
    }
}

pub(crate) async fn embedding_support(
    tx: &mut TenantTx,
    state: &AppState,
) -> Result<EmbeddingSupport, ApiError> {
    match &state.llm_gateway {
        Some(gateway) => gateway
            .embedding_support(tx, false)
            .await
            .map_err(|error| ApiError::Internal(Box::new(error))),
        None => Ok(EmbeddingSupport::NotConfigured),
    }
}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/fit", tag = "pipeline",
    operation_id = "getApplicationFit",
    description = "The fit of one application. Requires applications.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = FitEvaluation),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub(crate) async fn get_application_fit(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_application)): Path<(String, String)>,
) -> Result<Json<FitEvaluation>, ApiError> {
    let application = application_id(&raw_application)?;
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::ApplicationsRead)?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let card = repo::applications::get_card(&mut tx, unit, application)
        .await?
        .ok_or(ApiError::NotFound)?;
    let support = embedding_support(&mut tx, &state).await?;
    // An application with nothing to read is of an anonymized candidate, who consents to nothing.
    let (standing, scored) = read::detail(
        &mut tx,
        &state.digest_keys,
        &support,
        unit,
        CandidateId::from_uuid(card.candidate_id),
        application,
        state.clock.now(),
    )
    .await?
    .unwrap_or((Standing::NotScored(Reason::NoConsent), None));
    let explanation = read::explanation(
        &mut tx,
        &state.digest_keys,
        &support,
        unit,
        application,
        standing,
        scored.as_ref(),
        state.clock.now(),
    )
    .await?;
    let masker = state.extensions.pii_masker.as_ref();
    let viewer = scope.ctx.viewer();
    // Distance says where a candidate lives, so it is masked as their address is.
    let distance = if masker.reveals(viewer, unit, &[PiiField::PostalAddress]) {
        distance::of_application(&mut tx, &state, &scope, &card).await?
    } else {
        None
    };
    tx.commit().await?;
    // A skill name is free text of the resume, which may hold any personal data.
    let reveals_resume = masker.reveals(viewer, unit, &PiiField::ALL);
    let mut body = FitEvaluation {
        summary: summary(standing),
        subscores: None,
        fit_raw: None,
        settings: None,
        criteria: Vec::new(),
        resume_parse_id: None,
        ai_audit_entry_id: None,
        evaluated_at: None,
        distance,
        explanation: explanation
            .map(|found| explained(found, reveals_resume))
            .transpose()?,
    };
    if let Some(scored) = scored {
        body.subscores = Some(FitSubscores {
            overall_skill_sim: scored.overall_skill_sim,
            recent_skill_sim: scored.recent_skill_sim,
            seniority_fit: scored.seniority_fit,
        });
        body.fit_raw = Some(scored.fit_raw);
        body.settings = Some(settings(&scored.settings)?);
        body.criteria = scored
            .criteria
            .into_iter()
            .map(|criterion| FitCriterion {
                criterion_id: criterion.criterion_id,
                name: criterion.name,
                weight: criterion.weight,
                must_have: criterion.must_have,
                similarity: criterion.similarity,
                best_skill: criterion.best_skill.filter(|_| reveals_resume),
                best_recent_skill: criterion.best_recent_skill.filter(|_| reveals_resume),
                months_since_used: criterion.months_since_used,
                recency_factor: criterion.recency_factor,
            })
            .collect();
        body.resume_parse_id = Some(scored.resume_parse_id);
        body.ai_audit_entry_id = scored.ai_audit_entry_id;
        body.evaluated_at = Some(scored.evaluated_at.to_string());
    }
    Ok(Json(body))
}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/fit/evaluate", tag = "pipeline",
    operation_id = "evaluateApplicationFit",
    description = "Ask for an application to be scored. Requires applications.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    responses(
        (status = 202, description = "Queued."),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Consent-required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub(crate) async fn evaluate_application_fit(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_application)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let application = application_id(&raw_application)?;
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::ApplicationsManage)?;
    // Taken before the transaction: its first use registers the queue through the pool.
    let queue = state.resume_queue().await?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let card = repo::applications::get_card(&mut tx, unit, application)
        .await?
        .ok_or(ApiError::NotFound)?;
    require_active_consent(
        &mut tx,
        unit,
        CandidateId::from_uuid(card.candidate_id),
        Purpose::AiScoring,
        state.clock.now(),
    )
    .await
    .map_err(|error| match error {
        ConsentError::Database(error) => error.into(),
        ConsentError::NotFound => ApiError::NotFound,
        ConsentError::NoActiveConsent { .. } | ConsentError::CandidateAnonymized => {
            ApiError::ConsentRequired {
                purpose: Purpose::AiScoring,
            }
        }
        error @ ConsentError::ProofFromAnotherTransaction => ApiError::internal(error),
    })?;
    reset_claims(&mut tx, application).await?;
    request_evaluation(queue, &mut tx, unit, application).await?;
    tx.commit().await?;
    Ok(StatusCode::ACCEPTED)
}

fn application_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| ApiError::NotFound)
}

/// A statement and a quote are free text about the resume, so a caller who may not see all of it
/// gets neither.
fn explained(stored: read::Explanation, reveals_resume: bool) -> Result<FitExplanation, ApiError> {
    let mut body = serde_json::json!({
        "status": stored.status,
        "items": stored.items,
        "downgraded_count": stored.downgraded_count,
        "generated_at": stored.generated_at.map(|at| at.to_string()),
        "provider": stored.provider,
        "model": stored.model,
    });
    if !reveals_resume && let Some(items) = body["items"].as_array_mut() {
        for item in items {
            item["statement"] = serde_json::Value::Null;
            item["citation"] = serde_json::Value::Null;
        }
    }
    serde_json::from_value(body).map_err(ApiError::internal)
}

/// The stored settings under the names of the contract, which are the stored ones.
fn settings(stored: &ats_core::fit::MatchSettings) -> Result<MatchSettings, ApiError> {
    serde_json::to_value(stored)
        .and_then(serde_json::from_value)
        .map_err(ApiError::internal)
}

/// The queue a change of `job` needs, taken before the transaction that writes: its first use
/// registers it through the pool. `None` when the job has nothing to score again.
pub(crate) async fn reevaluation_queue<'a>(
    state: &'a AppState,
    scope: &BusinessUnitScope,
    job: JobId,
) -> Result<Option<&'a ResumeQueues>, ApiError> {
    let mut read = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let held = has_resumes(&mut read, scope.business_unit.id, job).await?;
    drop(read);
    if held {
        Ok(Some(state.resume_queue().await?))
    } else {
        Ok(None)
    }
}

/// Asks, in the transaction that opened the job or changed its criteria, for its applications to
/// be scored again.
pub(crate) async fn reevaluate(
    queue: Option<&ResumeQueues>,
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
) -> Result<(), ApiError> {
    if !has_resumes(tx, unit, job).await? {
        return Ok(());
    }
    // A resume stored since the queue was looked for: nothing is written, and a retry finds it.
    let queue = queue.ok_or_else(|| {
        ApiError::service_unavailable("a resume was stored while the job changed")
    })?;
    Ok(request_reevaluation(queue, tx, unit, job).await?)
}

pub(crate) fn reason(reason: Reason) -> FitReason {
    match reason {
        Reason::NoConsent => FitReason::NoConsent,
        Reason::NoResume => FitReason::NoResume,
        Reason::ParsePending => FitReason::ParsePending,
        Reason::ParseFailed => FitReason::ParseFailed,
        Reason::NoCriteria => FitReason::NoCriteria,
        Reason::Stale => FitReason::Stale,
        Reason::AiNotConfigured => FitReason::AiNotConfigured,
        Reason::CapabilityUnsupported => FitReason::CapabilityUnsupported,
        Reason::EvaluationFailed => FitReason::EvaluationFailed,
    }
}

pub(crate) fn summary(standing: Standing) -> FitSummary {
    let unscored = |status, why| FitSummary {
        status,
        score: None,
        score_100: None,
        tier: None,
        reason: Some(reason(why)),
    };
    match standing {
        Standing::Scored { score_halves, tier } => FitSummary {
            status: FitStatus::Scored,
            score: Some(format!("{}.{}", score_halves / 2, (score_halves % 2) * 5)),
            score_100: Some(score_halves * 10),
            tier: Some(match tier {
                FitTier::High => FitTierName::High,
                FitTier::Medium => FitTierName::Medium,
                FitTier::Low => FitTierName::Low,
            }),
            reason: None,
        },
        Standing::Pending(why) => unscored(FitStatus::Pending, why),
        Standing::NotScored(why) => unscored(FitStatus::NotScored, why),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_score_is_a_decimal_string() {
        for (score_halves, text) in [(0, "0.0"), (7, "3.5"), (10, "5.0")] {
            let fit = summary(Standing::Scored {
                score_halves,
                tier: FitTier::Low,
            });
            assert_eq!(fit.score.as_deref(), Some(text));
        }
    }
}
