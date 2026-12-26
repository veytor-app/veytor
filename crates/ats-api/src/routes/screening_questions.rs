//! A job's screening questions (async screening spec §5.2, §7.4, decision P7).
//!
//! `GET` needs `jobs.read` and `PUT` needs `jobs.manage` in the job's unit. A screening question
//! is a question to a candidate in the employer's name, so every text of the set (each question,
//! each criterion, each follow-up) passes the legal guardrail with the rules of scope `all` and
//! the knockout rules of the job's language and country: a `block` finding refuses the write with
//! `422` and the finding's pointer and code, and a `warn` finding is stored and returned. The
//! write runs in one guarded transaction that locks the job row and re-reads the caller under
//! the locks (ADR 0007 §1), and edits change future sessions only.

use ats_core::auth::permissions::UnitPermission;
use ats_core::country_packs::{CountryPackRegistry, Severity};
use ats_core::ids::{BusinessUnitId, JobId};
use ats_core::jobs::JobStatus;
use ats_core::jobs::guardrail::{ComplianceReport, Finding};
use ats_core::messaging::guard::{self, Caller, GuardError};
use ats_core::messaging::screening::{self, CriterionInput, QuestionInput, ScreeningQuestion};
use ats_core::privacy::audit::{AuditEvent, NewAuditEntry, Subject, TraceId};
use ats_core::repo;
use ats_core::repo::screening_question_sets::StoredQuestionSet;
use axum::extract::{Path, State};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{
    AuthContext, BusinessUnitScope,
    scope::{self, DeferredBusinessUnitScope},
};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::jobs::ComplianceBody;
use crate::routes::team::{credential_accepted, end_guarded};

/// What a good answer contains.
#[derive(Debug, Serialize, ToSchema)]
pub struct ScreeningCriterionBody {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub text: String,
}

/// One screening question.
// `Debug` leaves the staff texts out (spec §4).
#[derive(Serialize, ToSchema)]
pub struct ScreeningQuestionBody {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub text: String,
    pub criteria: Vec<ScreeningCriterionBody>,
    /// The probe sent when the answer is vague; `null` means the pack's default probe.
    pub follow_up: Option<String>,
}

impl std::fmt::Debug for ScreeningQuestionBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScreeningQuestionBody")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// A job's screening questions.
#[derive(Debug, Serialize, ToSchema)]
pub struct ScreeningQuestionSetBody {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub job_id: Uuid,
    pub questions: Vec<ScreeningQuestionBody>,
    /// The legal guardrail's findings on the stored questions, computed on every read with the
    /// rules of the running build. A stored set has no `block` finding when it was written; a
    /// later rule release can add one.
    pub compliance: ComplianceBody,
    #[schema(format = "date-time")]
    pub created_at: String,
    #[schema(format = "date-time")]
    pub updated_at: String,
}

/// A criterion as a request gives it.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ScreeningCriterionRequest {
    /// Absent for a new criterion: the server assigns one.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub id: Option<Uuid>,
    /// What a good answer contains, 1 to 200 characters.
    pub text: String,
}

/// A question as a request gives it.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ScreeningQuestionRequest {
    /// Absent for a new question: the server assigns one.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub id: Option<Uuid>,
    /// 1 to 500 characters.
    pub text: String,
    /// 1 to 5 criteria.
    pub criteria: Vec<ScreeningCriterionRequest>,
    /// 1 to 300 characters; `null` or absent for the pack's default probe.
    #[serde(default)]
    pub follow_up: Option<String>,
}

/// The whole set of questions, replacing the stored one.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PutScreeningQuestions {
    /// 1 to 10 questions.
    pub questions: Vec<ScreeningQuestionRequest>,
}

fn body(set: StoredQuestionSet, findings: Vec<Finding>) -> ScreeningQuestionSetBody {
    let blocking = screening::blocks(&findings);
    let compliance = ComplianceReport {
        rules_version: CountryPackRegistry::rules_version().to_owned(),
        findings,
        blocking,
    };
    ScreeningQuestionSetBody {
        id: set.id.as_uuid(),
        job_id: set.job_id.as_uuid(),
        questions: set.questions.into_iter().map(question_body).collect(),
        compliance: compliance.into(),
        created_at: set.created_at.to_string(),
        updated_at: set.updated_at.to_string(),
    }
}

fn question_body(question: ScreeningQuestion) -> ScreeningQuestionBody {
    ScreeningQuestionBody {
        id: question.id,
        text: question.text,
        criteria: question
            .criteria
            .into_iter()
            .map(|c| ScreeningCriterionBody {
                id: c.id,
                text: c.text,
            })
            .collect(),
        follow_up: question.follow_up,
    }
}

fn job_id(raw: &str) -> Result<JobId, ApiError> {
    Uuid::parse_str(raw)
        .map(JobId::from_uuid)
        .map_err(|_| ApiError::NotFound)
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

/// A job's screening questions.
///
/// Needs `jobs.read` in the unit. Besides the questions, `compliance` holds the legal guardrail's
/// findings on them.
#[utoipa::path(
    get,
    path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/screening-questions",
    tag = "screening",
    operation_id = "getScreeningQuestions",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("job_id" = String, Path, format = "uuid", description = "The job's ID."),
    ),
    responses(
        (status = 200, description = "The job's screening questions.", body = ScreeningQuestionSetBody),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `jobs.read` in it.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), no such job in the unit, or the job has no screening questions.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_screening_questions(
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
) -> Result<Json<ScreeningQuestionSetBody>, ApiError> {
    let id = job_id(&raw_id)?;
    let unit = scope.business_unit.id;
    let mut tx = scope.ctx.tenant_tx().await?;
    let job = repo::jobs::get(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    scope.ctx.require_in(unit, UnitPermission::JobsRead)?;
    let set = repo::screening_question_sets::get(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    tx.commit().await?;
    let findings = screening::check(
        &set.questions,
        job.content.language,
        job.content.location.country,
    );
    Ok(Json(body(set, findings)))
}

/// Save a job's screening questions.
///
/// Needs `jobs.manage` in the unit. The body is the job's whole set, 1 to 10 questions, replacing
/// the stored one: a question or criterion without an `id` gets one. Each question, criterion,
/// and follow-up passes the legal guardrail like a knockout question: a `block` finding refuses
/// the write with `422`, code `compliance.<rule_id>` and the pointer of the text
/// (`/questions/<i>/text`, `/questions/<i>/criteria/<j>/text`, or `/questions/<i>/follow_up`),
/// and a `warn` finding is stored and listed under `compliance`. A `closed` or `filled` job
/// answers `409 job-state-conflict`. Edits change future sessions only.
#[utoipa::path(
    put,
    path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/screening-questions",
    tag = "screening",
    operation_id = "putScreeningQuestions",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("job_id" = String, Path, format = "uuid", description = "The job's ID."),
    ),
    request_body = PutScreeningQuestions,
    responses(
        (status = 200, description = "The stored questions.", body = ScreeningQuestionSetBody),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Job State Conflict: the job is `closed` or `filled`. `detail` names its status.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Codes: `questions.count`, `question.invalid_length`, `question.duplicate_id`, `criteria.count`, `criterion.invalid_length`, `criterion.duplicate_id`, `follow_up.invalid_length`, `text.control_characters`, and `compliance.<rule_id>` for a text the guardrail blocks; or a field is missing, unknown, or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn put_screening_questions(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: DeferredBusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    request: Result<ApiJson<PutScreeningQuestions>, ApiError>,
) -> Result<Json<ScreeningQuestionSetBody>, ApiError> {
    let result = async {
        let ApiJson(request) = request?;
        save_screening_questions(
            &state,
            request_id,
            &scope.deferred.0,
            scope.business_unit.id,
            &raw_id,
            request,
        )
        .await
    }
    .await;
    if credential_accepted(&result) || matches!(result, Err(ApiError::JobStateConflict { .. })) {
        scope.deferred.record_accepted(&state).await;
    }
    result
}

async fn save_screening_questions(
    state: &AppState,
    request_id: Option<Extension<RequestId>>,
    ctx: &AuthContext,
    unit: BusinessUnitId,
    raw_id: &str,
    request: PutScreeningQuestions,
) -> Result<Json<ScreeningQuestionSetBody>, ApiError> {
    let id = job_id(raw_id)?;
    // A caller who may not change the job is refused without waiting for its row lock.
    let mut tx = ctx.tenant_tx().await?;
    repo::jobs::get(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    tx.commit().await?;
    ctx.require_in(unit, UnitPermission::JobsManage)?;
    let questions = screening::validate(
        request
            .questions
            .into_iter()
            .map(|q| QuestionInput {
                id: q.id,
                text: q.text,
                criteria: q
                    .criteria
                    .into_iter()
                    .map(|c| CriterionInput {
                        id: c.id,
                        text: c.text,
                    })
                    .collect(),
                follow_up: q.follow_up,
            })
            .collect(),
    )
    .map_err(|issues| ApiError::Validation(issues.into_iter().map(FieldError::from).collect()))?;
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
    let outcome = async {
        repo::organizations::lock(&mut tx)
            .await
            .map_err(|e| guard_error(e.into(), state))?;
        // Every change to a job's data locks the job's row first (ADR 0005 §1).
        let job = repo::jobs::get_for_update(&mut tx, unit, id)
            .await?
            .ok_or(ApiError::NotFound)?;
        let checked = guard::recheck(&mut tx, caller, state.clock.as_ref())
            .await
            .map_err(|e| guard_error(e, state))?;
        let current_unit = repo::business_units::get(&mut tx, unit).await?;
        scope::resolve(&checked.permissions, current_unit)?;
        checked
            .permissions
            .require_in(unit, UnitPermission::JobsManage)?;
        if matches!(job.status, JobStatus::Closed | JobStatus::Filled) {
            return Err(ApiError::JobStateConflict { status: job.status });
        }
        let findings = screening::check(
            &questions,
            job.content.language,
            job.content.location.country,
        );
        if screening::blocks(&findings) {
            return Err(ApiError::Validation(
                findings
                    .iter()
                    .filter(|f| f.severity == Severity::Block)
                    .map(|f| {
                        FieldError::with_code(
                            f.pointer.clone(),
                            f.code(),
                            "This text asks about, or rewards, a characteristic the law protects.",
                        )
                    })
                    .collect(),
            ));
        }
        let set = repo::screening_question_sets::save(&mut tx, unit, id, &questions, checked.now)
            .await?
            .ok_or(ApiError::NotFound)?;
        repo::audit_logs::append(
            &mut tx,
            &NewAuditEntry {
                business_unit_id: Some(unit),
                actor: ctx.actor(),
                subject: Subject::Job(id),
                event: AuditEvent::ScreeningQuestionsUpdated {
                    job_id: id,
                    questions: questions.len() as u64,
                },
                trace_id: TraceId::parse(trace_id(&request_id)),
                occurred_at: checked.now,
            },
        )
        .await?;
        Ok::<_, ApiError>((set, findings))
    }
    .await;
    let (set, findings) = end_guarded(tx, outcome, state.lock_timeout).await?;
    tracing::info!(
        event = "screening.questions_updated",
        outcome = "success",
        organization_id = %ctx.organization_id,
        business_unit_id = %unit,
        job_id = %id,
        questions = questions.len(),
        trace_id = trace_id(&request_id),
        "security event"
    );
    Ok(Json(body(set, findings)))
}
