//! Staff submission views and issuance (assessment spec §7.3).

use ats_core::assessments::disc;
use ats_core::assessments::staff::{self, Staff, StaffError, Submission};
use ats_core::auth::permissions::UnitPermission;
use ats_core::extensions::pii::PiiField;
use ats_core::ids::AssessmentTemplateId;
use ats_core::privacy::audit::TraceId;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use super::assessments::{template_error, unit_country};
use super::auth::trace_id;
use super::masking::PersonMasker;
use super::team::{database_error, end_guarded, path_id};
use crate::app::AppState;
use crate::auth::BusinessUnitScope;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SendAssessment {
    #[schema(value_type = String, format = "uuid")]
    template_id: Uuid,
    time_limit_minutes: Option<i64>,
    passing_score: Option<i64>,
    #[schema(value_type = Option<String>, format = "uuid")]
    advance_to_stage_id: Option<Uuid>,
    expires_in_days: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct AlreadySent<'a> {
    #[serde(flatten)]
    pub problem: ProblemDetails<'a>,
    #[schema(value_type = String, format = "uuid")]
    pub submission_id: Uuid,
}

#[derive(Serialize, ToSchema)]
pub struct AssessmentCandidate {
    #[schema(value_type = String, format = "uuid")]
    id: Uuid,
    #[schema(required = true)]
    full_name: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct AssessmentTemplate {
    #[schema(value_type = String, format = "uuid")]
    id: Uuid,
    title: String,
    kind: String,
}

#[derive(Serialize, ToSchema)]
pub struct AssessmentScore {
    earned_points: i32,
    total_points: i32,
    percent_hundredths: i32,
}

#[derive(Serialize, ToSchema)]
pub struct AssessmentProgression {
    outcome: String,
    #[schema(required = true, value_type = Option<String>, format = "uuid")]
    transition_id: Option<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub struct AssessmentSubmission {
    #[schema(value_type = String, format = "uuid")]
    id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    application_id: Uuid,
    candidate: AssessmentCandidate,
    template: AssessmentTemplate,
    status: String,
    #[schema(required = true)]
    cancel_reason: Option<String>,
    invited_by: serde_json::Value,
    #[schema(format = "date-time")]
    invited_at: String,
    #[schema(format = "date-time")]
    expires_at: String,
    link_version: i32,
    #[schema(required = true, format = "date-time")]
    started_at: Option<String>,
    #[schema(required = true, format = "date-time")]
    deadline_at: Option<String>,
    #[schema(required = true, format = "date-time")]
    finalized_at: Option<String>,
    #[schema(required = true)]
    time_limit_minutes: Option<i16>,
    #[schema(value_type = String, format = "uuid")]
    invited_stage_id: Uuid,
    #[schema(required = true)]
    passing_score: Option<i16>,
    #[schema(required = true, value_type = Option<String>, format = "uuid")]
    advance_to_stage_id: Option<Uuid>,
    invitation_email: String,
    #[schema(required = true)]
    score: Option<AssessmentScore>,
    #[schema(required = true)]
    knockout_flagged: Option<bool>,
    #[schema(required = true)]
    passed: Option<bool>,
    results_erased: bool,
    results_voided: bool,
    #[schema(required = true)]
    progression: Option<AssessmentProgression>,
    #[schema(required = true)]
    disc: Option<super::assessments::DiscVectorBody>,
    disc_incomplete: bool,
    #[schema(required = true)]
    ideal_disc: Option<super::assessments::DiscVectorBody>,
    #[schema(required = true)]
    disc_distance: Option<u16>,
}

#[derive(Serialize, ToSchema)]
pub struct AssessmentList {
    items: Vec<AssessmentSubmission>,
}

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
        cancel_reason: row.cancel_reason,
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
            outcome,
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
    post, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/assessments",
    tag = "assessments", operation_id = "sendAssessment",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    request_body = SendAssessment,
    responses(
        (status = 201, description = "Assessment created.", body = AssessmentSubmission),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Requires assessments.manage.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Unknown application or template.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Already sent, held or archived.", body = AlreadySent, content_type = "application/problem+json"),
        (status = 410, description = "Candidate anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid settings or blocked template.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service unavailable.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
    ),
)]
pub async fn send(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    request_id: Option<Extension<RequestId>>,
    Path((_, application)): Path<(String, String)>,
    ApiJson(input): ApiJson<SendAssessment>,
) -> Result<(StatusCode, Json<AssessmentSubmission>), ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::AssessmentsManage)?;
    if state.assessment_link_key.is_none() {
        return Err(ApiError::service_unavailable(std::io::Error::other(
            "assessment key unavailable",
        )));
    }
    let application = path_id(&application)?;
    let staff = Staff {
        unit,
        country: unit_country(&scope)?,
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
    let row = end_guarded(tx, outcome, state.lock_timeout).await?;
    Ok((StatusCode::CREATED, Json(view(&state, &scope, row))))
}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/assessments",
    tag = "assessments", operation_id = "listApplicationAssessments",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Newest submissions first.", body = AssessmentList),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Requires assessments.read.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Unknown application.", body = ProblemDetails, content_type = "application/problem+json"),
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
