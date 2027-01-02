//! Staff submission views and issuance (assessment spec §7.3).

use ats_core::assessments::disc;
use ats_core::assessments::staff::{self, Staff, StaffError, Submission};
use ats_core::auth::permissions::UnitPermission;
use ats_core::extensions::pii::PiiField;
use ats_core::ids::{AssessmentSubmissionId, AssessmentTemplateId};
use ats_core::privacy::audit::TraceId;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::IntoResponse;
use axum::{Extension, Json};

use super::assessments::{disc_blocks, question_body, template_error};
use super::auth::trace_id;
use super::masking::PersonMasker;
use super::team::{database_error, end_guarded_write, path_id};
use crate::app::AppState;
use crate::auth::BusinessUnitScope;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use ats_core::assessments::credential::AssessmentLinkKey;

use crate::assessment_contract::{
    AssessmentCandidate, AssessmentDetail, AssessmentList, AssessmentProgression, AssessmentScore,
    AssessmentSubmission, AssessmentTemplate, ResendAssessment, SendAssessment, SendConflict,
    SharedAssessment, StaffItem, VoidAssessment, VoidReason,
};

fn time(micros: i64) -> String {
    jiff::Timestamp::from_microsecond(micros)
        .expect("valid stored time")
        .to_string()
}

fn view(state: &AppState, scope: &BusinessUnitScope, row: Submission) -> AssessmentSubmission {
    let masker = PersonMasker {
        masker: state.extensions.pii_masker.as_ref(),
        viewer: scope.ctx.viewer(),
        business_unit: scope.business_unit.id,
    };
    let full_name = masker.optional_field(
        PiiField::FullName,
        "full_name",
        row.full_name.as_deref(),
        &mut Vec::new(),
    );
    let score = row
        .earned_points
        .zip(row.total_points)
        .map(|(earned_points, total_points)| AssessmentScore {
            earned_points,
            total_points,
            percent_hundredths: if total_points == 0 {
                0
            } else {
                10000 * earned_points / total_points
            },
        });
    let disc = row.disc.map(|value| value.0);
    let ideal = row.ideal_disc.map(|value| value.0);
    let disc_incomplete = row.kind == "disc"
        && matches!(row.status.as_str(), "submitted" | "timed_out")
        && !row.results_erased
        && !row.results_voided
        && disc.is_none();
    AssessmentSubmission {
        id: row.id,
        application_id: row.application_id,
        candidate: AssessmentCandidate {
            id: row.candidate_id,
            full_name,
        },
        template: AssessmentTemplate {
            id: row.template_id,
            title: row.template_snapshot.0.title,
            kind: row.kind,
        },
        status: row.status,
        cancel_reason: row
            .cancel_reason
            .and_then(|value| serde_json::from_value(serde_json::Value::String(value)).ok()),
        invited_by: row.invited_by,
        invited_at: time(row.invited_at),
        expires_at: time(row.expires_at),
        link_version: row.link_version,
        started_at: row.started_at.map(time),
        deadline_at: row.deadline_at.map(time),
        finalized_at: row.finalized_at.map(time),
        time_limit_minutes: row.time_limit_minutes,
        invited_stage_id: row.invited_stage_id,
        passing_score: row.passing_score,
        advance_to_stage_id: row.advance_to_stage_id,
        invitation_email: row.invitation_email,
        score,
        knockout_flagged: row.knockout_flagged,
        passed: row.passed,
        results_erased: row.results_erased,
        results_voided: row.results_voided,
        progression: row.progression.map(|outcome| AssessmentProgression {
            outcome: serde_json::from_value(serde_json::Value::String(outcome))
                .expect("stored progression outcome"),
            transition_id: row.progression_transition_id,
        }),
        disc: disc.map(Into::into),
        ideal_disc: ideal.map(Into::into),
        disc_incomplete,
        disc_distance: disc
            .zip(ideal)
            .map(|(actual, expected)| disc::distance(actual, expected)),
    }
}

fn error(state: &AppState, error: StaffError) -> ApiError {
    match error {
        StaffError::Database(error) => database_error(error, state.lock_timeout),
        StaffError::Template(error) => template_error(error, state),
        StaffError::Held => ApiError::ApplicationHeld,
        StaffError::Anonymized => ApiError::CandidateAnonymized,
        StaffError::NotFound => ApiError::NotFound,
        StaffError::AlreadySent(submission_id) => ApiError::AssessmentAlreadySent { submission_id },
        StaffError::Finalized => ApiError::AssessmentFinalized,
        StaffError::NotFinal => ApiError::AssessmentNotFinal,
        StaffError::Invalid(pointer, code) => ApiError::Validation(vec![FieldError::with_code(
            pointer,
            code,
            "Check the assessment settings.",
        )]),
    }
}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/assessments", tag = "assessments", operation_id = "sendAssessment",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    request_body = SendAssessment,
    responses(
        (status = 201, description = "Assessment operation successful.", body = AssessmentSubmission),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Authentication required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Resource not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "assessment-already-sent, application-held or template-archived.", body = SendConflict, content_type = "application/problem+json"),
        (status = 422, description = "Invalid assessment input.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "service-unavailable.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
    ),

)]
pub async fn send(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    request_id: Option<Extension<RequestId>>,
    Path((_, application)): Path<(String, String)>,
    input: Result<ApiJson<SendAssessment>, ApiError>,
) -> Result<(StatusCode, Json<AssessmentSubmission>), ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::AssessmentsManage)?;
    require_key(&state)?;
    let ApiJson(input) = input?;
    let application = path_id(&application)?;
    let staff = Staff {
        unit,
        principal: scope.ctx.created_by(),
        trace_id: TraceId::parse(trace_id(&request_id)),
        queue: state.assessment_jobs().await?,
    };
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let outcome = async {
        let id = staff
            .send(
                &mut tx,
                application,
                staff::SendSettings {
                    template: AssessmentTemplateId::from_uuid(input.template_id),
                    time_limit_minutes: input.time_limit_minutes,
                    passing_score: input.passing_score,
                    advance_to_stage_id: input.advance_to_stage_id,
                    expires_in_days: input.expires_in_days,
                },
            )
            .await?;
        staff::detail(&mut tx, unit, id).await
    }
    .await
    .map_err(|err| error(&state, err));
    let row = end_guarded_write(tx, outcome, state.lock_timeout).await?;
    Ok((StatusCode::CREATED, Json(view(&state, &scope, row))))
}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/assessments", tag = "assessments", operation_id = "listApplicationAssessments",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),

    responses(
        (status = 200, description = "Assessment read successful.", body = AssessmentList),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Authentication required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Resource not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),

)]
pub async fn list(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, application)): Path<(String, String)>,
) -> Result<Json<AssessmentList>, ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::AssessmentsRead)?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let rows = staff::read(&mut tx, unit, Some(path_id(&application)?), None)
        .await
        .map_err(|err| error(&state, err))?;
    tx.commit().await?;
    Ok(Json(AssessmentList {
        items: rows
            .into_iter()
            .map(|row| view(&state, &scope, row))
            .collect(),
    }))
}

fn require_key(state: &AppState) -> Result<&AssessmentLinkKey, ApiError> {
    state.assessment_link_key.as_ref().ok_or_else(|| {
        ApiError::service_unavailable(std::io::Error::other("assessment key unavailable"))
    })
}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}", tag = "assessments", operation_id = "getAssessmentSubmission",
    params(("business_unit_id" = String, Path, format = "uuid"), ("submission_id" = String, Path, format = "uuid")),

    responses(
        (status = 200, description = "Assessment read successful.", body = AssessmentDetail),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Authentication required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Resource not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),

)]

pub async fn detail(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, id)): Path<(String, String)>,
) -> Result<Json<AssessmentDetail>, ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::AssessmentsRead)?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let row = staff::detail(
        &mut tx,
        unit,
        AssessmentSubmissionId::from_uuid(path_id(&id)?),
    )
    .await
    .map_err(|err| error(&state, err))?;
    tx.commit().await?;
    let answers = &row.answers.0;
    let questions = if row.kind == "disc" {
        disc_blocks()
            .into_iter()
            .map(|block| StaffItem::Block {
                id: block.id.to_owned(),
                statements: block.statements,
                answer: answers.get(block.id).cloned(),
            })
            .collect()
    } else {
        row.template_snapshot
            .0
            .questions
            .iter()
            .map(|question| {
                let answer = answers.get(&question.id.to_string()).cloned();
                let earned = (row.earned_points.is_some() && question.points > 0).then(|| {
                    answers
                        .score(std::slice::from_ref(question), None)
                        .earned_points
                        > 0
                });
                StaffItem::Question {
                    question: question_body(question.clone()),
                    answer,
                    earned,
                }
            })
            .collect()
    };
    Ok(Json(AssessmentDetail {
        submission: view(&state, &scope, row),
        questions,
    }))
}

enum Action {
    Resend(ResendAssessment),
    Cancel,
    Void(VoidReason),
}

async fn change(
    state: AppState,
    scope: BusinessUnitScope,
    id: String,
    request_id: Option<Extension<RequestId>>,
    action: Result<Action, ApiError>,
) -> Result<Json<AssessmentSubmission>, ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::AssessmentsManage)?;
    let action = action?;
    if matches!(action, Action::Resend(_)) {
        require_key(&state)?;
    }
    let id = AssessmentSubmissionId::from_uuid(path_id(&id)?);
    let staff = Staff {
        unit,
        principal: scope.ctx.created_by(),
        trace_id: TraceId::parse(trace_id(&request_id)),
        queue: state.assessment_jobs().await?,
    };
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let outcome = async {
        match action {
            Action::Resend(input) => {
                staff.resend(&mut tx, id, input.expires_in_days).await?;
            }
            Action::Cancel => staff.cancel(&mut tx, id).await?,
            Action::Void(reason) => {
                staff
                    .void(
                        &mut tx,
                        id,
                        match reason {
                            VoidReason::WrongRecipient => staff::VoidReason::WrongRecipient,
                            VoidReason::SentInError => staff::VoidReason::SentInError,
                            VoidReason::Other => staff::VoidReason::Other,
                        },
                    )
                    .await?
            }
        }
        staff::detail(&mut tx, unit, id).await
    }
    .await
    .map_err(|err| error(&state, err));
    let row = end_guarded_write(tx, outcome, state.lock_timeout).await?;
    Ok(Json(view(&state, &scope, row)))
}
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/resend", tag = "assessments", operation_id = "resendAssessment",
    params(("business_unit_id" = String, Path, format = "uuid"), ("submission_id" = String, Path, format = "uuid")),
    request_body = ResendAssessment,
    responses(
        (status = 200, description = "Assessment operation successful.", body = AssessmentSubmission),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Authentication required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Resource not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "assessment-finalized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid assessment input.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "service-unavailable.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
    ),

)]

pub async fn resend(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, id)): Path<(String, String)>,
    request_id: Option<Extension<RequestId>>,
    input: Result<ApiJson<ResendAssessment>, ApiError>,
) -> Result<Json<AssessmentSubmission>, ApiError> {
    change(
        state,
        scope,
        id,
        request_id,
        input.map(|ApiJson(input)| Action::Resend(input)),
    )
    .await
}
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/cancel", tag = "assessments", operation_id = "cancelAssessment",
    params(("business_unit_id" = String, Path, format = "uuid"), ("submission_id" = String, Path, format = "uuid")),

    responses(
        (status = 200, description = "Assessment operation successful.", body = AssessmentSubmission),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Authentication required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Resource not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "assessment-finalized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid assessment input.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "service-unavailable.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
    ),

)]

pub async fn cancel(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, id)): Path<(String, String)>,
    request_id: Option<Extension<RequestId>>,
) -> Result<Json<AssessmentSubmission>, ApiError> {
    change(state, scope, id, request_id, Ok(Action::Cancel)).await
}
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/void", tag = "assessments", operation_id = "voidAssessment",
    params(("business_unit_id" = String, Path, format = "uuid"), ("submission_id" = String, Path, format = "uuid")),
    request_body = VoidAssessment,
    responses(
        (status = 200, description = "Assessment operation successful.", body = AssessmentSubmission),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Authentication required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Resource not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "assessment-not-final or assessment-finalized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid assessment input.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "service-unavailable.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
    ),

)]

pub async fn void(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, id)): Path<(String, String)>,
    request_id: Option<Extension<RequestId>>,
    input: Result<ApiJson<VoidAssessment>, ApiError>,
) -> Result<Json<AssessmentSubmission>, ApiError> {
    change(
        state,
        scope,
        id,
        request_id,
        input.map(|ApiJson(input)| Action::Void(input.reason)),
    )
    .await
}
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/assessment-submissions/{submission_id}/share", tag = "assessments", operation_id = "shareAssessment",
    params(("business_unit_id" = String, Path, format = "uuid"), ("submission_id" = String, Path, format = "uuid")),

    responses(
        (status = 200, description = "Assessment operation successful.", body = SharedAssessment),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Authentication required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Resource not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "assessment-finalized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid assessment input.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "service-unavailable.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
    ),

)]

pub async fn share(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, id)): Path<(String, String)>,
    request_id: Option<Extension<RequestId>>,
) -> Result<impl IntoResponse, ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::AssessmentsManage)?;
    let key = require_key(&state)?;
    let id = AssessmentSubmissionId::from_uuid(path_id(&id)?);
    // Refused before the link version is raised, which would end the link the candidate holds.
    let origin = state
        .auth
        .public_origin
        .as_deref()
        .ok_or_else(|| ApiError::internal("PUBLIC_ORIGIN is not set"))?
        .trim_end_matches('/');
    let staff = Staff {
        unit,
        principal: scope.ctx.created_by(),
        trace_id: TraceId::parse(trace_id(&request_id)),
        queue: state.assessment_jobs().await?,
    };
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let outcome = staff
        .share(&mut tx, id)
        .await
        .map_err(|err| error(&state, err));
    let version = end_guarded_write(tx, outcome, state.lock_timeout).await?;
    let url = format!(
        "{origin}/assessments/open#token={}",
        key.issue(id.as_uuid(), version)
    );
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(SharedAssessment { url }),
    ))
}
