//! `GET /v1/portal/applications` (resume matching spec §7.10). What a session reads is decided
//! by `ats_core::portal::projection`; this module only maps it to the public types.

use ats_core::fit::{ExplanationDimension as Dimension, ExplanationPolarity as Polarity};
use ats_core::portal::PortalAccess;
use ats_core::portal::applications::{
    self, PortalApplication as Application, PortalEvaluation as Evaluation,
};
use axum::Json;
use axum::extract::State;

use crate::app::AppState;
use crate::auth::portal::PortalSession;
use crate::error::{ApiError, ProblemDetails};
use crate::resume_matching_contract::{
    ExplanationDimension, ExplanationPolarity, PortalApplication, PortalApplicationJob,
    PortalApplicationList, PortalApplicationsStatus, PortalEvaluation, PortalEvaluationCriterion,
    PortalEvaluationReview,
};
use crate::routes::candidate_exports::ExportOmission;
use crate::routes::fit::embedding_support;

/// The signed-in candidate's applications, newest first.
///
/// A phone session never gets an evaluation, and an unenrolled one gets no application. An
/// evaluation is the explanation of the fit in plain language, without a score or a rank.
#[utoipa::path(
    get,
    path = "/v1/portal/applications",
    tag = "portal",
    operation_id = "listPortalApplications",
    responses(
        (status = 200, description = "The candidate's applications.", body = PortalApplicationList),
        (status = 401, description = "Unauthenticated: no portal session, or it expired or ended; or the request carries an `Authorization` header.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: the candidate's record stayed locked by another change, or too many portal requests are in progress. Nothing was done; retry the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_portal_applications(
    State(state): State<AppState>,
    session: PortalSession,
) -> Result<Json<PortalApplicationList>, ApiError> {
    let ctx = session.admit(&state).await?;
    let mut tx = ctx.tenant_tx(PortalAccess::Read).await?;
    let support = embedding_support(&mut tx, &state).await?;
    let list = applications::applications(&mut tx, &ctx.principal, &support, state.clock.now())
        .await?
        .ok_or(ApiError::Unauthenticated)?;
    tx.commit().await?;
    let (status, omitted) = if list.withheld == 0 {
        (PortalApplicationsStatus::Complete, Vec::new())
    } else {
        (
            PortalApplicationsStatus::Partial,
            vec![ExportOmission {
                section: "application_fit_evaluations".to_owned(),
                count: list.withheld,
                reason: "confirmed_under_previous_address".to_owned(),
            }],
        )
    };
    Ok(Json(PortalApplicationList {
        items: list.items.into_iter().map(application).collect(),
        status,
        omitted,
    }))
}

fn application(row: Application) -> PortalApplication {
    PortalApplication {
        id: row.id,
        job: PortalApplicationJob {
            title: row.job_title,
        },
        business_unit_name: row.business_unit_name,
        created_at: row.created_at.to_string(),
        evaluation: row.evaluation.map(evaluation),
    }
}

fn evaluation(stored: Evaluation) -> PortalEvaluation {
    PortalEvaluation {
        ai_audit_entry_id: stored.ai_audit_entry_id,
        evaluated_at: stored.evaluated_at.to_string(),
        criteria: stored
            .criteria
            .into_iter()
            .map(|criterion| PortalEvaluationCriterion {
                name: criterion.name,
                dimension: match criterion.dimension {
                    Dimension::SkillRelevance => ExplanationDimension::SkillRelevance,
                    Dimension::ExperienceRelevance => ExplanationDimension::ExperienceRelevance,
                },
                polarity: match criterion.polarity {
                    Polarity::Supporting => ExplanationPolarity::Supporting,
                    Polarity::Contradicting => ExplanationPolarity::Contradicting,
                    Polarity::Missing => ExplanationPolarity::Missing,
                    Polarity::Unverified => ExplanationPolarity::Unverified,
                },
                statement: criterion.statement,
                quote: criterion.quote,
            })
            .collect(),
        human_review: stored
            .human_review
            .map(|(request_id, status)| PortalEvaluationReview {
                request_id,
                status: status.as_str().to_owned(),
            }),
    }
}
