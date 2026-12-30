//! Assessment templates, the DISC instrument, and a job's ideal DISC profile (assessments spec
//! §7.2).

use ats_core::assessments::disc::{self, Dimension, DiscVector, INSTRUMENT_V1};
use ats_core::assessments::ideal;
use ats_core::assessments::templates::{
    self, ChoiceInput, Cursor, QuestionInput, QuestionType, Template, TemplateError, TemplateInput,
    TemplateKind, TemplatePatch,
};
use ats_core::auth::permissions::UnitPermission;
use ats_core::country_packs::CountryCode;
use ats_core::ids::{AssessmentTemplateId, BusinessUnitId, JobId};
use ats_core::jobs::JobStatus;
use ats_core::jobs::guardrail::Finding;
use ats_core::privacy::audit::{AuditEvent, NewAuditEntry, Subject, TraceId};
use ats_core::repo;
use ats_core::tenancy::TenantTx;
use axum::extract::{Path, Query, State, rejection::QueryRejection};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{AuthContext, BusinessUnitScope};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::jobs::{
    ComplianceBody, CreatedByBody, JobLanguageName, created_by_body, finding_body, job_id,
};
use crate::routes::patch::present;
use crate::routes::team::{database_error, end_guarded_write, path_id};

const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 100;

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AssessmentOptionRequest {
    /// Assigned when missing; a knockout names its options by it.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub id: Option<Uuid>,
    pub label: String,
    #[serde(default)]
    pub correct: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AssessmentKnockoutRequest {
    #[schema(value_type = Vec<String>)]
    pub disqualifying_option_ids: Vec<Uuid>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AssessmentQuestionRequest {
    /// Assigned when missing; keep it to keep the question's identity.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub id: Option<Uuid>,
    #[serde(rename = "type")]
    #[schema(value_type = AssessmentQuestionTypeName)]
    pub kind: QuestionType,
    pub prompt: String,
    /// 2 to 10 for a choice question, none for `free_text`.
    #[serde(default)]
    pub options: Vec<AssessmentOptionRequest>,
    /// 0 to 100. A question with points is scored.
    #[serde(default)]
    pub points: i64,
    #[serde(default)]
    pub knockout: Option<AssessmentKnockoutRequest>,
}

/// The schema of a question's `type`; the values are those of the core type.
#[derive(ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AssessmentQuestionTypeName {
    SingleChoice,
    MultipleChoice,
    FreeText,
}

/// The schema of a template's `kind`; the values are those of the core type.
#[derive(ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AssessmentKindName {
    Questionnaire,
    Technical,
    Disc,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateAssessmentTemplate {
    #[schema(value_type = AssessmentKindName)]
    pub kind: TemplateKind,
    pub title: String,
    /// Default `en-US`.
    #[serde(default)]
    pub language: Option<JobLanguageName>,
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub time_limit_minutes: Option<i64>,
    #[serde(default)]
    pub questions: Vec<AssessmentQuestionRequest>,
}

/// An edit: a missing member keeps its value. The kind never changes.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateAssessmentTemplate {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub language: Option<JobLanguageName>,
    #[serde(default)]
    pub instructions: Option<String>,
    /// `null` removes the limit.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<i64>)]
    pub time_limit_minutes: Option<Option<i64>>,
    /// The whole list, replacing the stored one.
    #[serde(default)]
    pub questions: Option<Vec<AssessmentQuestionRequest>>,
}

#[derive(Serialize, ToSchema)]
pub struct AssessmentOptionBody {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub label: String,
    pub correct: bool,
}

#[derive(Serialize, ToSchema)]
pub struct AssessmentKnockoutBody {
    #[schema(value_type = Vec<String>)]
    pub disqualifying_option_ids: Vec<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub struct AssessmentQuestionBody {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[serde(rename = "type")]
    #[schema(value_type = AssessmentQuestionTypeName)]
    pub kind: QuestionType,
    pub prompt: String,
    pub options: Vec<AssessmentOptionBody>,
    pub points: u8,
    #[schema(required = true)]
    pub knockout: Option<AssessmentKnockoutBody>,
}

#[derive(Serialize, ToSchema)]
pub struct AssessmentTemplateBody {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = AssessmentKindName)]
    pub kind: TemplateKind,
    pub title: String,
    pub language: JobLanguageName,
    pub instructions: String,
    #[schema(required = true)]
    pub time_limit_minutes: Option<u16>,
    /// `talvoro-disc-v1` for a `disc` template, else `null`.
    #[schema(required = true)]
    pub instrument: Option<&'static str>,
    /// Answer keys included: staff only.
    pub questions: Vec<AssessmentQuestionBody>,
    /// The legal guardrail's findings, computed on every read with the rules of the unit's
    /// country. Each `code` is `assessment.compliance.<rule_id>`.
    pub compliance: ComplianceBody,
    #[schema(required = true, format = "date-time")]
    pub archived_at: Option<String>,
    pub created_by: CreatedByBody,
    #[schema(format = "date-time")]
    pub created_at: String,
    #[schema(format = "date-time")]
    pub updated_at: String,
}

#[derive(Serialize, ToSchema)]
pub struct AssessmentTemplateList {
    /// Newest first.
    pub items: Vec<AssessmentTemplateBody>,
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListAssessmentTemplatesQuery {
    #[param(value_type = Option<AssessmentKindName>)]
    pub kind: Option<TemplateKind>,
    /// Default `false`.
    #[serde(default)]
    pub include_archived: bool,
    pub cursor: Option<String>,
    #[param(minimum = 1, maximum = 100)]
    pub limit: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct DiscStatementBody {
    pub id: &'static str,
    /// `D`, `I`, `S`, or `C`.
    pub dimension: &'static str,
}

#[derive(Serialize, ToSchema)]
pub struct DiscBlockBody {
    pub id: &'static str,
    pub statements: Vec<DiscStatementBody>,
}

#[derive(Serialize, ToSchema)]
pub struct DiscInstrumentBody {
    pub id: &'static str,
    pub blocks: Vec<DiscBlockBody>,
}

/// Four weights: each 0 to 10,000, with a positive sum.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct IdealDiscProfileRequest {
    pub d: i64,
    pub i: i64,
    pub s: i64,
    pub c: i64,
}

/// Four shares in hundredths of a percent that add up to 10,000.
#[derive(Debug, Serialize, ToSchema)]
pub struct DiscVectorBody {
    pub d: u16,
    pub i: u16,
    pub s: u16,
    pub c: u16,
}

impl From<DiscVector> for DiscVectorBody {
    fn from(v: DiscVector) -> Self {
        Self {
            d: v.d,
            i: v.i,
            s: v.s,
            c: v.c,
        }
    }
}

pub(super) fn unit_country(scope: &BusinessUnitScope) -> Result<CountryCode, ApiError> {
    CountryCode::parse(&scope.business_unit.country_code)
        .ok_or_else(|| ApiError::internal("a business unit holds an unknown country code"))
}

async fn locked_country(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    state: &AppState,
) -> Result<CountryCode, ApiError> {
    let code = repo::business_units::country_code_for_share(tx, unit)
        .await
        .map_err(|error| database_error(error, state.lock_timeout))?
        .ok_or(ApiError::NotFound)?;
    CountryCode::parse(&code)
        .ok_or_else(|| ApiError::internal("a business unit holds an unknown country code"))
}

fn template_request<T>(request: Result<ApiJson<T>, ApiError>) -> Result<T, ApiError> {
    request.map(|ApiJson(input)| input).map_err(|error| {
        let ApiError::Validation(mut errors) = error else {
            return error;
        };
        for field in &mut errors {
            let code = match field.pointer.split('/').collect::<Vec<_>>().as_slice() {
                ["", "questions", _, "type"] => "assessment.question_type",
                ["", "questions", _, "knockout", ..] => "assessment.knockout_options",
                ["", "questions", ..] => "assessment.invalid_question",
                _ => continue,
            };
            field.code = Some(code.to_owned());
        }
        ApiError::Validation(errors)
    })
}

fn body(template: Template, country: CountryCode) -> AssessmentTemplateBody {
    let report = templates::check(&template.content, &[country]);
    let compliance = ComplianceBody {
        rules_version: report.rules_version,
        blocking: report.blocking,
        findings: report
            .findings
            .into_iter()
            .map(|finding| {
                let code = assessment_code(&finding);
                let mut body = finding_body(finding);
                body.code = code;
                body
            })
            .collect(),
    };
    let content = template.content;
    AssessmentTemplateBody {
        id: template.id.as_uuid(),
        kind: template.kind,
        title: content.title,
        language: content.language.into(),
        instructions: content.instructions,
        time_limit_minutes: content.time_limit_minutes,
        instrument: (template.kind == TemplateKind::Disc).then_some(templates::DISC_INSTRUMENT),
        questions: content
            .questions
            .into_iter()
            .map(|q| AssessmentQuestionBody {
                id: q.id.as_uuid(),
                kind: q.kind,
                prompt: q.prompt,
                options: q
                    .options
                    .into_iter()
                    .map(|o| AssessmentOptionBody {
                        id: o.id.as_uuid(),
                        label: o.label,
                        correct: o.correct,
                    })
                    .collect(),
                points: q.points,
                knockout: q.knockout.map(|k| AssessmentKnockoutBody {
                    disqualifying_option_ids: k
                        .disqualifying_option_ids
                        .into_iter()
                        .map(|id| id.as_uuid())
                        .collect(),
                }),
            })
            .collect(),
        compliance,
        archived_at: template.archived_at.map(|at| at.to_string()),
        created_by: created_by_body(template.created_by),
        created_at: template.created_at.to_string(),
        updated_at: template.updated_at.to_string(),
    }
}

fn assessment_code(finding: &Finding) -> String {
    format!("assessment.{}", finding.code())
}

fn question(q: AssessmentQuestionRequest) -> QuestionInput {
    QuestionInput {
        id: q.id,
        kind: q.kind,
        prompt: q.prompt,
        options: q
            .options
            .into_iter()
            .map(|o| ChoiceInput {
                id: o.id,
                label: o.label,
                correct: o.correct,
            })
            .collect(),
        points: q.points,
        disqualifying_option_ids: q.knockout.map(|k| k.disqualifying_option_ids),
    }
}

pub(super) fn template_error(error: TemplateError, state: &AppState) -> ApiError {
    match error {
        TemplateError::Database(error) => database_error(error, state.lock_timeout),
        TemplateError::NotFound => ApiError::NotFound,
        TemplateError::Archived => ApiError::TemplateArchived,
        TemplateError::Invalid(issues) => ApiError::Validation(
            issues
                .into_iter()
                .map(|issue| FieldError::with_code(issue.pointer, issue.code, issue.message))
                .collect(),
        ),
        TemplateError::Blocked(findings) => ApiError::Validation(
            findings
                .into_iter()
                .map(|finding| {
                    let offset = |value: usize| u32::try_from(value).unwrap_or(u32::MAX);
                    let mut error = FieldError::with_code(
                        finding.pointer.clone(),
                        assessment_code(&finding),
                        "This text asks about, or rewards, a characteristic the law protects.",
                    );
                    error.start = finding.text.as_ref().map(|at| offset(at.start));
                    error.end = finding.text.as_ref().map(|at| offset(at.end));
                    error
                })
                .collect(),
        ),
    }
}

fn template_id(raw: &str) -> Result<AssessmentTemplateId, ApiError> {
    Ok(AssessmentTemplateId::from_uuid(path_id(raw)?))
}

/// Appends an audit row of this request: IDs and field names only (spec §4).
async fn audit(
    tx: &mut TenantTx,
    ctx: &AuthContext,
    unit: BusinessUnitId,
    subject: Subject,
    event: AuditEvent,
    request_id: &Option<Extension<RequestId>>,
    state: &AppState,
) -> Result<(), ApiError> {
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor: ctx.actor(),
            subject,
            event,
            trace_id: TraceId::parse(trace_id(request_id)),
            occurred_at: state.clock.now(),
        },
    )
    .await?;
    Ok(())
}

/// A business unit's assessment templates.
///
/// Needs `assessments.read` in the unit. Newest first, `limit` per page (default 50, at most
/// 100). Archived templates are listed only with `include_archived`.
#[utoipa::path(
    get,
    path = "/v1/business-units/{business_unit_id}/assessment-templates",
    tag = "assessments",
    operation_id = "listAssessmentTemplates",
    params(("business_unit_id" = String, Path, format = "uuid"), ListAssessmentTemplatesQuery),
    responses(
        (status = 200, description = "A page of the unit's templates.", body = AssessmentTemplateList),
        (status = 400, description = "Malformed Request: a query parameter is not valid.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Requires assessments.read.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "No such unit in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_assessment_templates(
    scope: BusinessUnitScope,
    query: Result<Query<ListAssessmentTemplatesQuery>, QueryRejection>,
) -> Result<Json<AssessmentTemplateList>, ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::AssessmentsRead)?;
    let Query(query) = query.map_err(|_| ApiError::MalformedRequest)?;
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ApiError::MalformedRequest);
    }
    let after = query
        .cursor
        .as_deref()
        .map(|text| Cursor::decode(text).ok_or(ApiError::MalformedRequest))
        .transpose()?;
    let country = unit_country(&scope)?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let mut found = templates::list(
        &mut tx,
        unit,
        query.kind,
        query.include_archived,
        after,
        limit + 1,
    )
    .await?;
    tx.commit().await?;
    let more = found.len() > limit as usize;
    found.truncate(limit as usize);
    let next_cursor = found
        .last()
        .filter(|_| more)
        .map(|last| last.cursor().encode());
    Ok(Json(AssessmentTemplateList {
        items: found.into_iter().map(|t| body(t, country)).collect(),
        next_cursor,
    }))
}

/// Create an assessment template.
///
/// Needs `assessments.manage` in the unit. The legal guardrail checks every text in both
/// languages: a `block` finding refuses the template with `422`, one error per finding, with
/// the code `assessment.compliance.<rule_id>`, the pointer, `start`, and `end`.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/assessment-templates",
    tag = "assessments",
    operation_id = "createAssessmentTemplate",
    params(("business_unit_id" = String, Path, format = "uuid")),
    request_body = CreateAssessmentTemplate,
    responses(
        (status = 201, description = "The new template.", body = AssessmentTemplateBody),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Requires assessments.manage.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "No such unit in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid fields, or a text the legal guardrail blocks.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A lock timeout rolled back the write and provides Retry-After. For `outcome-unknown` the commit may have succeeded. Check the current state before retrying.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn create_assessment_template(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    request: Result<ApiJson<CreateAssessmentTemplate>, ApiError>,
) -> Result<(StatusCode, Json<AssessmentTemplateBody>), ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::AssessmentsManage)?;
    let input = template_request(request)?;
    let content = TemplateInput {
        title: input.title,
        language: input
            .language
            .map(Into::into)
            .unwrap_or(ats_core::jobs::JobLanguage::EnUs),
        instructions: input.instructions,
        time_limit_minutes: input.time_limit_minutes,
        questions: input.questions.into_iter().map(question).collect(),
    };
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let outcome = async {
        let country = locked_country(&mut tx, unit, &state).await?;
        let template = templates::create(
            &mut tx,
            unit,
            country,
            input.kind,
            content,
            scope.ctx.created_by(),
            state.clock.now(),
        )
        .await
        .map_err(|e| template_error(e, &state))?;
        audit(
            &mut tx,
            &scope.ctx,
            unit,
            Subject::AssessmentTemplate(template.id),
            AuditEvent::AssessmentTemplateCreated,
            &request_id,
            &state,
        )
        .await?;
        Ok::<_, ApiError>((template, country))
    }
    .await;
    let (template, country) = end_guarded_write(tx, outcome, state.lock_timeout).await?;
    Ok((StatusCode::CREATED, Json(body(template, country))))
}

/// An assessment template.
///
/// Needs `assessments.read` in the unit. `compliance` reports the current rules' findings.
#[utoipa::path(
    get,
    path = "/v1/business-units/{business_unit_id}/assessment-templates/{template_id}",
    tag = "assessments",
    operation_id = "getAssessmentTemplate",
    params(("business_unit_id" = String, Path, format = "uuid"), ("template_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The template.", body = AssessmentTemplateBody),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Requires assessments.read.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "No such template in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_assessment_template(
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
) -> Result<Json<AssessmentTemplateBody>, ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::AssessmentsRead)?;
    let id = template_id(&raw_id)?;
    let country = unit_country(&scope)?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let template = templates::get(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    tx.commit().await?;
    Ok(Json(body(template, country)))
}

/// Edit an assessment template.
///
/// Needs `assessments.manage` in the unit. The whole resulting template is validated and
/// checked again, so one stored before a rule existed saves only once the finding is fixed.
#[utoipa::path(
    patch,
    path = "/v1/business-units/{business_unit_id}/assessment-templates/{template_id}",
    tag = "assessments",
    operation_id = "updateAssessmentTemplate",
    params(("business_unit_id" = String, Path, format = "uuid"), ("template_id" = String, Path, format = "uuid")),
    request_body = UpdateAssessmentTemplate,
    responses(
        (status = 200, description = "The template after the edit.", body = AssessmentTemplateBody),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Requires assessments.manage.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "No such template in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Template Archived.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid fields, or a text the legal guardrail blocks.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A lock timeout rolled back the write and provides Retry-After. For `outcome-unknown` the commit may have succeeded. Check the current state before retrying.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn update_assessment_template(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    request: Result<ApiJson<UpdateAssessmentTemplate>, ApiError>,
) -> Result<Json<AssessmentTemplateBody>, ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::AssessmentsManage)?;
    let id = template_id(&raw_id)?;
    let input = template_request(request)?;
    let patch = TemplatePatch {
        title: input.title,
        language: input.language.map(Into::into),
        instructions: input.instructions,
        time_limit_minutes: input.time_limit_minutes,
        questions: input
            .questions
            .map(|questions| questions.into_iter().map(question).collect()),
    };
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let outcome = async {
        let country = locked_country(&mut tx, unit, &state).await?;
        let (template, fields) =
            templates::update(&mut tx, unit, country, id, patch, state.clock.now())
                .await
                .map_err(|e| template_error(e, &state))?;
        if !fields.is_empty() {
            audit(
                &mut tx,
                &scope.ctx,
                unit,
                Subject::AssessmentTemplate(id),
                AuditEvent::AssessmentTemplateUpdated { fields },
                &request_id,
                &state,
            )
            .await?;
        }
        Ok::<_, ApiError>((template, country))
    }
    .await;
    let (template, country) = end_guarded_write(tx, outcome, state.lock_timeout).await?;
    Ok(Json(body(template, country)))
}

/// Archive an assessment template.
///
/// Needs `assessments.manage` in the unit. An archived template stays listed and readable, but
/// cannot be edited or sent. Archiving it again changes nothing.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/assessment-templates/{template_id}/archive",
    tag = "assessments",
    operation_id = "archiveAssessmentTemplate",
    params(("business_unit_id" = String, Path, format = "uuid"), ("template_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The archived template.", body = AssessmentTemplateBody),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Requires assessments.manage.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "No such template in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A lock timeout rolled back the write and provides Retry-After. For `outcome-unknown` the commit may have succeeded. Check the current state before retrying.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn archive_assessment_template(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
) -> Result<Json<AssessmentTemplateBody>, ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::AssessmentsManage)?;
    let id = template_id(&raw_id)?;
    let country = unit_country(&scope)?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let outcome = async {
        let (template, changed) = templates::archive(&mut tx, unit, id, state.clock.now())
            .await
            .map_err(|e| template_error(e, &state))?;
        if changed {
            audit(
                &mut tx,
                &scope.ctx,
                unit,
                Subject::AssessmentTemplate(id),
                AuditEvent::AssessmentTemplateArchived,
                &request_id,
                &state,
            )
            .await?;
        }
        Ok::<_, ApiError>(template)
    }
    .await;
    let template = end_guarded_write(tx, outcome, state.lock_timeout).await?;
    Ok(Json(body(template, country)))
}

/// The built-in DISC instrument: its blocks and statement IDs. The texts are the client's
/// translations.
///
/// Needs `assessments.read` in the unit.
#[utoipa::path(
    get,
    path = "/v1/business-units/{business_unit_id}/assessment-instruments/talvoro-disc-v1",
    tag = "assessments",
    operation_id = "getDiscInstrument",
    params(("business_unit_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The instrument.", body = DiscInstrumentBody),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Requires assessments.read.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "No such unit in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_disc_instrument(
    scope: BusinessUnitScope,
) -> Result<Json<DiscInstrumentBody>, ApiError> {
    scope
        .ctx
        .require_in(scope.business_unit.id, UnitPermission::AssessmentsRead)?;
    Ok(Json(DiscInstrumentBody {
        id: INSTRUMENT_V1.id,
        blocks: INSTRUMENT_V1
            .blocks
            .iter()
            .map(|block| DiscBlockBody {
                id: block.id,
                statements: block
                    .statement_ids
                    .iter()
                    .zip(block.dimensions)
                    .map(|(id, dimension)| DiscStatementBody {
                        id,
                        dimension: match dimension {
                            Dimension::D => "D",
                            Dimension::I => "I",
                            Dimension::S => "S",
                            Dimension::C => "C",
                        },
                    })
                    .collect(),
            })
            .collect(),
    }))
}

fn weights(input: &IdealDiscProfileRequest) -> Result<DiscVector, ApiError> {
    let mut errors = Vec::new();
    let weights = [
        ("/d", input.d),
        ("/i", input.i),
        ("/s", input.s),
        ("/c", input.c),
    ]
    .map(|(pointer, value)| {
        u32::try_from(value)
            .ok()
            .filter(|v| *v <= 10_000)
            .unwrap_or_else(|| {
                errors.push(FieldError::with_code(
                    pointer,
                    "assessment.disc_weight_range",
                    "Each weight is 0 to 10,000.",
                ));
                0
            })
    });
    if !errors.is_empty() {
        return Err(ApiError::Validation(errors));
    }
    disc::normalize(weights).map_err(|_| {
        ApiError::Validation(vec![FieldError::with_code(
            "",
            "assessment.disc_weights_zero",
            "Give at least one weight above zero.",
        )])
    })
}

/// Sets or removes the profile under the job's row lock, and records the change.
async fn change_profile(
    state: &AppState,
    scope: &BusinessUnitScope,
    request_id: &Option<Extension<RequestId>>,
    raw_id: &str,
    profile: impl FnOnce() -> Result<Option<DiscVector>, ApiError>,
) -> Result<Option<DiscVector>, ApiError> {
    let unit = scope.business_unit.id;
    let id: JobId = job_id(raw_id)?;
    // A caller who may not change the job is refused without waiting for its row lock.
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    crate::routes::jobs::require_manage(&mut tx, scope, id).await?;
    tx.commit().await?;
    let profile = profile()?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let outcome = async {
        let job = repo::jobs::get_for_update(&mut tx, unit, id)
            .await?
            .ok_or(ApiError::NotFound)?;
        if matches!(job.status, JobStatus::Closed | JobStatus::Filled) {
            return Err(ApiError::JobStateConflict { status: job.status });
        }
        let stored = ideal::of_jobs(&mut tx, unit, &[id]).await?.remove(&id);
        if stored != profile {
            ideal::set(&mut tx, unit, id, profile).await?;
            audit(
                &mut tx,
                &scope.ctx,
                unit,
                Subject::Job(id),
                AuditEvent::JobIdealDiscProfileChanged,
                request_id,
                state,
            )
            .await?;
        }
        Ok::<_, ApiError>(profile)
    }
    .await;
    end_guarded_write(tx, outcome, state.lock_timeout).await
}

/// Set a job's ideal DISC profile.
///
/// Needs `jobs.manage` in the unit. The four weights are normalized to shares that add up to
/// 10,000, and those are stored and returned. It is not job content: it sends nothing back to
/// approval and no public page carries it.
#[utoipa::path(
    put,
    path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/ideal-disc-profile",
    tag = "assessments",
    operation_id = "putIdealDiscProfile",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid")),
    request_body = IdealDiscProfileRequest,
    responses(
        (status = 200, description = "The stored profile.", body = DiscVectorBody),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Requires jobs.manage.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "No such job in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Job State Conflict: the job is `closed` or `filled`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "A weight is outside 0 to 10,000, or all are zero.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A lock timeout rolled back the write and provides Retry-After. For `outcome-unknown` the commit may have succeeded. Check the current state before retrying.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn put_ideal_disc_profile(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    ApiJson(input): ApiJson<IdealDiscProfileRequest>,
) -> Result<Json<DiscVectorBody>, ApiError> {
    let profile = change_profile(&state, &scope, &request_id, &raw_id, || {
        weights(&input).map(Some)
    })
    .await?
    .ok_or(ApiError::NotFound)?;
    Ok(Json(profile.into()))
}

/// Remove a job's ideal DISC profile.
///
/// Needs `jobs.manage` in the unit.
#[utoipa::path(
    delete,
    path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/ideal-disc-profile",
    tag = "assessments",
    operation_id = "deleteIdealDiscProfile",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid")),
    responses(
        (status = 204, description = "The job has no ideal profile."),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Requires jobs.manage.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "No such job in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Job State Conflict: the job is `closed` or `filled`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A lock timeout rolled back the write and provides Retry-After. For `outcome-unknown` the commit may have succeeded. Check the current state before retrying.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn delete_ideal_disc_profile(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    change_profile(&state, &scope, &request_id, &raw_id, || Ok(None)).await?;
    Ok(StatusCode::NO_CONTENT)
}
