//! Assessment consumer preview. This document is separate from the live API.

use ats_core::assessments::runner::{RunnerNotice, RunnerState, SubmitStatus};
use ats_core::assessments::scoring::{Answer, Answers};
use serde::{Deserialize, Serialize};
use utoipa::openapi::{
    RefOr,
    header::Header,
    schema::{ObjectBuilder, Type},
};
use utoipa::{OpenApi, ToSchema};
use uuid::Uuid;

use crate::error::ProblemDetails;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SendAssessment {
    #[schema(value_type = String, format = "uuid")]
    pub template_id: Uuid,
    pub time_limit_minutes: Option<i64>,
    pub passing_score: Option<i64>,
    #[schema(value_type = Option<String>, format = "uuid")]
    pub advance_to_stage_id: Option<Uuid>,
    pub expires_in_days: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct SendConflict<'a> {
    #[serde(flatten)]
    pub problem: ProblemDetails<'a>,
    /// Present only for `assessment-already-sent`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
    pub submission_id: Option<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub struct StartConflict<'a> {
    #[serde(flatten)]
    pub problem: ProblemDetails<'a>,
    /// The current notice for `notice-changed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub notice: Option<RunnerNotice>,
}

#[derive(Serialize, ToSchema)]
pub struct AssessmentCandidate {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(required = true)]
    pub full_name: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct AssessmentTemplate {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub title: String,
    pub kind: String,
}

#[derive(Serialize, ToSchema)]
pub struct AssessmentScore {
    pub earned_points: i32,
    pub total_points: i32,
    pub percent_hundredths: i32,
}

/// Staff view of automatic progression, including results withheld after a void.
#[derive(Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProgressionOutcome {
    Advanced,
    Incomplete,
    NotPassed,
    Knockout,
    StageLeft,
    TargetUnavailable,
    JobNotOpen,
    Held,
    Erased,
    Voided,
}

#[derive(Serialize, ToSchema)]
pub struct AssessmentProgression {
    pub outcome: ProgressionOutcome,
    #[schema(required = true, value_type = Option<String>, format = "uuid")]
    pub transition_id: Option<Uuid>,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AssessmentCancellation {
    Staff,
    CandidateErased,
    RecipientChanged,
    StaffVoided,
}

#[derive(Serialize, ToSchema)]
pub struct AssessmentSubmission {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub application_id: Uuid,
    pub candidate: AssessmentCandidate,
    pub template: AssessmentTemplate,
    pub status: String,
    #[schema(required = true)]
    pub cancel_reason: Option<AssessmentCancellation>,
    pub invited_by: serde_json::Value,
    #[schema(format = "date-time")]
    pub invited_at: String,
    #[schema(format = "date-time")]
    pub expires_at: String,
    pub link_version: i32,
    #[schema(required = true, format = "date-time")]
    pub started_at: Option<String>,
    #[schema(required = true, format = "date-time")]
    pub deadline_at: Option<String>,
    #[schema(required = true, format = "date-time")]
    pub finalized_at: Option<String>,
    #[schema(required = true)]
    pub time_limit_minutes: Option<i16>,
    #[schema(value_type = String, format = "uuid")]
    pub invited_stage_id: Uuid,
    #[schema(required = true)]
    pub passing_score: Option<i16>,
    #[schema(required = true, value_type = Option<String>, format = "uuid")]
    pub advance_to_stage_id: Option<Uuid>,
    pub invitation_email: String,
    #[schema(required = true)]
    pub score: Option<AssessmentScore>,
    #[schema(required = true)]
    pub knockout_flagged: Option<bool>,
    #[schema(required = true)]
    pub passed: Option<bool>,
    pub results_erased: bool,
    pub results_voided: bool,
    #[schema(required = true)]
    pub progression: Option<AssessmentProgression>,
    #[schema(required = true)]
    pub disc: Option<crate::routes::assessments::DiscVectorBody>,
    pub disc_incomplete: bool,
    #[schema(required = true)]
    pub ideal_disc: Option<crate::routes::assessments::DiscVectorBody>,
    #[schema(required = true)]
    pub disc_distance: Option<u16>,
}

#[derive(Serialize, ToSchema)]
pub struct AssessmentList {
    pub items: Vec<AssessmentSubmission>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StartAssessment {
    pub notice_version: u32,
    pub notice_sha256: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SubmitAssessment {
    #[serde(default)]
    pub answers: Option<Answers>,
}

pub use ats_core::assessments::runner::SavedAnswer;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ResendAssessment {
    pub expires_in_days: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct SharedAssessment {
    pub url: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum VoidReason {
    WrongRecipient,
    SentInError,
    Other,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct VoidAssessment {
    pub reason: VoidReason,
}

#[derive(Serialize, ToSchema)]
pub struct AssessmentDetail {
    #[serde(flatten)]
    pub submission: AssessmentSubmission,
    pub questions: Vec<StaffItem>,
}

#[derive(Serialize, ToSchema)]
#[serde(untagged)]
pub enum StaffItem {
    Question {
        #[serde(flatten)]
        question: crate::routes::assessments::AssessmentQuestionBody,
        #[schema(required = true)]
        answer: Option<Answer>,
        #[schema(required = true)]
        earned: Option<bool>,
    },
    Block {
        id: String,
        statements: Vec<crate::routes::assessments::DiscStatementBody>,
        #[schema(required = true)]
        answer: Option<Answer>,
    },
}

#[utoipa::path(
    get, path = "/v1/assessments/current", tag = "assessments", operation_id = "getCurrentAssessment",
    params(("Authorization" = String, Header, description = "Assessment token from the link.")),

    responses(
        (status = 200, description = "Assessment read successful.", body = RunnerState),
        (status = 401, description = "invalid-token.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "rate-limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
        (status = 503, description = "service-unavailable.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
    ),
    security(()),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn get_current_assessment() {}

#[utoipa::path(
    get, path = "/v1/assessments/current/submit-status", tag = "assessments", operation_id = "getAssessmentSubmitStatus",
    params(("Authorization" = String, Header, description = "Assessment token from the link.")),

    responses(
        (status = 200, description = "Assessment read successful.", body = SubmitStatus),
        (status = 401, description = "invalid-token.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "rate-limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
        (status = 503, description = "service-unavailable.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
    ),
    security(()),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn get_assessment_submit_status() {}

#[utoipa::path(
    post, path = "/v1/assessments/current/start", tag = "assessments", operation_id = "startAssessment",
    params(("Authorization" = String, Header, description = "Assessment token from the link.")),
    request_body = StartAssessment,
    responses(
        (status = 200, description = "Assessment operation successful.", body = RunnerState),
        (status = 401, description = "invalid-token.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "rate-limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
        (status = 503, description = "service-unavailable.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
        (status = 409, description = "notice-changed or assessment-finalized.", body = StartConflict, content_type = "application/problem+json"),
        (status = 422, description = "Invalid assessment input.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
    security(()),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn start_assessment() {}

#[utoipa::path(
    put, path = "/v1/assessments/current/answers/{item_id}", tag = "assessments", operation_id = "saveAssessmentAnswer",
    params(("Authorization" = String, Header, description = "Assessment token from the link."), ("item_id" = String, Path)),
    request_body = Answer,
    responses(
        (status = 200, description = "Assessment operation successful.", body = SavedAnswer),
        (status = 401, description = "invalid-token.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "rate-limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
        (status = 503, description = "service-unavailable.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
        (status = 409, description = "assessment-not-started, assessment-time-over or assessment-finalized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid assessment input.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
    security(()),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn save_assessment_answer() {}

#[utoipa::path(
    post, path = "/v1/assessments/current/submit", tag = "assessments", operation_id = "submitAssessment",
    params(("Authorization" = String, Header, description = "Assessment token from the link.")),
    request_body = SubmitAssessment,
    responses(
        (status = 200, description = "Assessment operation successful.", body = RunnerState),
        (status = 401, description = "invalid-token.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "rate-limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
        (status = 503, description = "service-unavailable.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
        (status = 409, description = "assessment-not-started, assessment-time-over or assessment-finalized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid assessment input.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
    security(()),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn submit_assessment() {}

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
#[allow(dead_code)] // OpenAPI declaration only.
fn list_application_assessments() {}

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
#[allow(dead_code)] // OpenAPI declaration only.
fn send_assessment() {}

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
#[allow(dead_code)] // OpenAPI declaration only.
fn get_assessment_submission() {}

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
#[allow(dead_code)] // OpenAPI declaration only.
fn resend_assessment() {}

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
#[allow(dead_code)] // OpenAPI declaration only.
fn share_assessment() {}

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
#[allow(dead_code)] // OpenAPI declaration only.
fn cancel_assessment() {}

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
#[allow(dead_code)] // OpenAPI declaration only.
fn void_assessment() {}

#[derive(OpenApi)]
#[openapi(paths(
    get_current_assessment,
    get_assessment_submit_status,
    start_assessment,
    save_assessment_answer,
    submit_assessment,
    list_application_assessments,
    send_assessment,
    get_assessment_submission,
    resend_assessment,
    share_assessment,
    cancel_assessment,
    void_assessment
))]
struct AssessmentContract;

pub fn document() -> utoipa::openapi::OpenApi {
    let mut preview = AssessmentContract::openapi();
    cache_headers(&mut preview);
    for path in preview.paths.paths.values_mut() {
        for operation in [&mut path.get, &mut path.post, &mut path.put]
            .into_iter()
            .flatten()
        {
            operation.extensions = Some(
                [("x-contract-only", serde_json::Value::Bool(true))]
                    .into_iter()
                    .collect(),
            );
        }
    }
    preview
}

pub(crate) fn cache_headers(document: &mut utoipa::openapi::OpenApi) {
    for (route, path) in &mut document.paths.paths {
        if !route.starts_with("/v1/assessments/")
            && !route.contains("/assessment-submissions/")
            && !route.ends_with("/assessments")
        {
            continue;
        }
        for operation in [&mut path.get, &mut path.post, &mut path.put]
            .into_iter()
            .flatten()
        {
            for (status, response) in &mut operation.responses.responses {
                let policy = match (operation.operation_id.as_deref(), status.as_str()) {
                    _ if route.starts_with("/v1/assessments/") => "private, no-store",
                    (Some("shareAssessment"), "200") => "no-store",
                    (Some("sendAssessment" | "resendAssessment" | "shareAssessment"), "503") => {
                        "private, no-store"
                    }
                    _ => continue,
                };
                if let RefOr::T(response) = response {
                    response.headers.insert(
                        "Cache-Control".into(),
                        Header::new(
                            ObjectBuilder::new()
                                .schema_type(Type::String)
                                .enum_values(Some([policy]))
                                .build(),
                        ),
                    );
                }
            }
        }
    }
}
