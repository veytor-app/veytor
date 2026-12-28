//! Talent pool search contracts (talent-pool-search-and-rediscovery spec §§5.3, 6.3, 6.5,
//! 7.2–7.5), published for clients before the handlers ship. The rediscovery operations are
//! marked `x-contract-only` until their handlers ship.

use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};
use uuid::Uuid;

use crate::error::ProblemDetails;
use crate::pipeline_contract::{PipelineApplication, PipelineAutomationType};
use crate::resume_matching_contract::DistanceUnit;
use crate::routes::jobs::{RuleCategoryName, SalaryPeriodName, SeverityName};

macro_rules! names {
    ($($(#[$meta:meta])* $name:ident { $($variant:ident,)* })*) => {$(
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($variant,)*
        }
    )*};
}

names! {
    TalentSemanticUse { Used, Unavailable, NotRequested, }
    TalentKeyKind { Email, Phone, TaxId, LinkedinUrl, }
    TalentPreferenceMatch { Match, NotStated, }
    TalentNoteCode {
        ContractTypeUnknown,
        CurrencyUnknown,
        PostalCodeInvalid,
        RadiusWithoutPostalCode,
        RadiusClamped,
        ExperienceRangeInvalid,
        NumberReferenceUnknown,
    }
    RediscoveryTrigger { JobOpened, JobReopened, }
    RediscoveryRunStatus { Pending, Succeeded, Skipped, Failed, }
    RediscoverySemanticUse { Used, Unavailable, }
    RediscoveryFailureCode { JobNotOpen, JobChanged, ProviderError, }
    RediscoverySourceChannel { TalentRediscovery, }
    RediscoverySuggestionStatus { Suggested, Added, Dismissed, Superseded, }
    AddPlanOutcome { Runs, UnavailableNoEmail, }
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TalentSkillChip {
    #[schema(min_length = 1, max_length = 120)]
    pub name: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TalentExperienceFilter {
    #[serde(default)]
    #[schema(minimum = 0, maximum = 50)]
    pub min_years: Option<u32>,
    #[serde(default)]
    #[schema(minimum = 0, maximum = 50)]
    pub max_years: Option<u32>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TalentLocationFilter {
    pub country_code: String,
    #[serde(default)]
    pub postal_code: Option<String>,
    /// In the unit's distance unit. Only with a postal code.
    #[serde(default)]
    #[schema(minimum = 1, maximum = 500)]
    pub radius: Option<u32>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TalentCompensationFilter {
    /// Minor units of `currency`.
    #[schema(minimum = 0, maximum = 100000000000_i64)]
    pub max_cents: i64,
    pub currency: String,
    pub period: SalaryPeriodName,
}

#[derive(Clone, Default, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StructuredSearchFilter {
    #[serde(default)]
    #[schema(max_items = 10)]
    pub skills: Vec<TalentSkillChip>,
    #[serde(default)]
    pub experience: Option<TalentExperienceFilter>,
    #[serde(default)]
    pub location: Option<TalentLocationFilter>,
    #[serde(default)]
    pub compensation: Option<TalentCompensationFilter>,
    #[serde(default)]
    #[schema(max_items = 10)]
    pub contract_types: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TalentSearchRequest {
    #[schema(max_length = 500)]
    pub semantic_text: String,
    pub filter: StructuredSearchFilter,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub cursor: Option<String>,
    /// 25 when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, minimum = 1, maximum = 50)]
    pub limit: Option<u32>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct CandidateContact {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub full_name: String,
    /// Null when the candidate has no email, or the caller may not see it.
    #[schema(required = true)]
    pub email: Option<String>,
    #[schema(required = true)]
    pub phone: Option<String>,
    #[schema(required = true)]
    pub linkedin_url: Option<String>,
    #[schema(required = true)]
    pub country_code: Option<String>,
    pub anonymized: bool,
    pub masked_fields: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct TalentPosition {
    pub title: String,
    /// A month, `YYYY-MM`.
    pub start: String,
    /// Null while current.
    #[schema(required = true)]
    pub end: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct TalentSemanticMatch {
    pub rank: u32,
    /// Cosine similarity per mille.
    #[schema(minimum = 0, maximum = 1000)]
    pub similarity: u32,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct TalentTextMatch {
    pub rank: u32,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct TalentMatchedSkill {
    /// The search's skill chip, or the job's criterion.
    pub chip: String,
    pub skill: String,
    /// A month, `YYYY-MM`.
    #[schema(required = true)]
    pub last_used: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct TalentDistance {
    /// One decimal.
    pub value: f64,
    pub unit: DistanceUnit,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct TalentPreferences {
    pub pay: TalentPreferenceMatch,
    pub contract_type: TalentPreferenceMatch,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct MatchJustification {
    #[schema(required = true)]
    pub semantic: Option<TalentSemanticMatch>,
    #[schema(required = true)]
    pub text: Option<TalentTextMatch>,
    /// Null when withheld from the caller.
    #[schema(required = true)]
    pub matched_skills: Option<Vec<TalentMatchedSkill>>,
    pub experience_years: u32,
    #[schema(required = true)]
    pub distance: Option<TalentDistance>,
    /// Null when withheld from the caller.
    #[schema(required = true)]
    pub preferences: Option<TalentPreferences>,
    /// The members withheld from the caller.
    pub masked_fields: Vec<String>,
}

#[derive(Clone, Serialize, ToSchema)]
pub struct TalentSearchItem {
    pub rank: u32,
    pub candidate: CandidateContact,
    #[schema(required = true)]
    pub latest_position: Option<TalentPosition>,
    /// The fused score, in units of one billionth.
    pub rrf: i64,
    pub justification: MatchJustification,
}

/// A guardrail finding on a search: the members of a job's finding, plus what only a search has.
#[derive(Serialize, ToSchema)]
pub struct TalentSearchFinding {
    pub rule_id: String,
    pub severity: SeverityName,
    pub category: RuleCategoryName,
    /// `compliance.<rule_id>`.
    pub code: String,
    /// Absent for the findings that follow no single law, such as
    /// `talent_search.experience_cap` and `talent_search.protected_term`, a single word for sex
    /// or age that the search did not rank by.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub legal_reference: Option<String>,
    /// Such as `/semantic_text` or `/filter/skills/0/name`.
    pub pointer: String,
    /// UTF-16 code unit offset of the match in the submitted text. Absent for a finding on a
    /// filter value.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub start: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub end: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub excerpt: Option<String>,
    /// The words of a plain-words query that a filter value came from.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub source_text: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct TalentSearchResult {
    pub semantic: TalentSemanticUse,
    pub findings: Vec<TalentSearchFinding>,
    #[schema(maximum = 200)]
    pub total: u32,
    pub items: Vec<TalentSearchItem>,
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TalentKeyLookup {
    #[schema(min_length = 1, max_length = 320)]
    pub key: String,
}

#[derive(Clone, Serialize, ToSchema)]
pub struct TalentKeyMatch {
    pub key: TalentKeyKind,
    pub candidate: CandidateContact,
}

#[derive(Serialize, ToSchema)]
pub struct TalentKeyLookupResult {
    /// The kinds the text reads as. It says nothing about any candidate.
    pub key_kinds: Vec<TalentKeyKind>,
    pub items: Vec<TalentKeyMatch>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NaturalSearchRequest {
    #[schema(min_length = 1, max_length = 500)]
    pub query: String,
    /// 25 when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, minimum = 1, maximum = 50)]
    pub limit: Option<u32>,
}

/// A member of the interpretation that the server dropped or changed.
#[derive(Clone, Serialize, ToSchema)]
pub struct TalentSearchNote {
    pub code: TalentNoteCode,
    pub pointer: String,
}

#[derive(Serialize, ToSchema)]
pub struct SearchInterpretation {
    pub semantic_text: String,
    pub filter: StructuredSearchFilter,
    /// The parts of the query that no member holds.
    pub unparsed: Vec<String>,
    pub notes: Vec<TalentSearchNote>,
}

#[derive(Serialize, ToSchema)]
pub struct NaturalSearchResult {
    pub interpretation: SearchInterpretation,
    pub result: TalentSearchResult,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DesiredPay {
    /// Minor units of `currency`.
    #[schema(minimum = 0, maximum = 100000000000_i64)]
    pub min_cents: i64,
    pub currency: String,
    pub period: SalaryPeriodName,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct JobPreferences {
    // Both members are required: a write replaces the object, so a missing one would erase data.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(required = true)]
    pub desired_pay: Option<DesiredPay>,
    #[schema(required = true, max_items = 10)]
    pub contract_types: Vec<String>,
}

#[derive(Clone, Serialize, ToSchema)]
pub struct TalentRediscoveryRun {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub trigger: RediscoveryTrigger,
    pub status: RediscoveryRunStatus,
    #[schema(required = true)]
    pub semantic: Option<RediscoverySemanticUse>,
    #[schema(required = true)]
    pub failure_code: Option<RediscoveryFailureCode>,
    #[schema(format = DateTime)]
    pub created_at: String,
    #[schema(required = true, format = DateTime)]
    pub completed_at: Option<String>,
}

#[derive(Clone, Serialize, ToSchema)]
pub struct RediscoverySuggestion {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub job_id: Uuid,
    pub candidate: CandidateContact,
    pub source_channel: RediscoverySourceChannel,
    pub rank: u32,
    pub status: RediscoverySuggestionStatus,
    pub justification: MatchJustification,
    #[schema(format = DateTime)]
    pub created_at: String,
}

#[derive(Clone, Serialize, ToSchema)]
pub struct JobRediscovery {
    /// The job's latest run. Null when the job never had one.
    #[schema(required = true)]
    pub run: Option<TalentRediscoveryRun>,
    /// The listed suggestions, ranked `1…n` with no gap. Their number is the only count there is.
    #[schema(max_items = 20)]
    pub items: Vec<RediscoverySuggestion>,
}

#[derive(Clone, Serialize, ToSchema)]
pub struct AddPlanStage {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub name: String,
}

#[derive(Clone, Serialize, ToSchema)]
pub struct AddPlanAutomation {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub kind: PipelineAutomationType,
    pub outcome: AddPlanOutcome,
}

/// What an add would do now. The add is bound to it by `plan_token`.
#[derive(Clone, Serialize, ToSchema)]
pub struct AddPlan {
    /// The first active stage.
    pub stage: AddPlanStage,
    pub automations: Vec<AddPlanAutomation>,
    pub plan_token: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AddRediscoverySuggestion {
    /// The `plan_token` of the plan the user confirmed.
    pub plan_token: String,
}

/// An add can return a changed plan, a duplicate application, or another conflict.
#[derive(Serialize, ToSchema)]
pub struct RediscoveryAddConflict<'a> {
    #[serde(flatten)]
    pub problem: ProblemDetails<'a>,
    /// The existing application ID, present for application-exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
    pub application_id: Option<Uuid>,
    /// The current plan, present for add-plan-changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub add_plan: Option<AddPlan>,
}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/rediscovery", tag = "talent-pool",
    operation_id = "getJobRediscovery",
    description = "Contract preview. The job's latest run and the suggestions of its current run that are still `suggested`, whose candidate has no application to the job, and whose two consents are the ones they were made under. Requires applications.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The run and its listed suggestions.", body = JobRediscovery),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn get_job_rediscovery() {}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/rediscovery-suggestions/{suggestion_id}/add-plan", tag = "talent-pool",
    operation_id = "getRediscoveryAddPlan",
    description = "Contract preview. What adding the suggestion would do now. Requires applications.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("suggestion_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The plan.", body = AddPlan),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "not-found: also when a consent the suggestion was made under is no longer the active one.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "conflict (not `suggested`, or not of the job's current run), job-state-conflict, or pipeline-not-ready.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn get_rediscovery_add_plan() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/rediscovery-suggestions/{suggestion_id}/add", tag = "talent-pool",
    operation_id = "addRediscoverySuggestion",
    description = "Contract preview. Creates the application in the first active stage with source `talent_rediscovery`. Requires applications.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("suggestion_id" = String, Path, format = "uuid")),
    request_body = AddRediscoverySuggestion,
    responses(
        (status = 201, description = "Created.", body = PipelineApplication),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "add-plan-changed with the current add_plan, application-exists with the existing application_id, conflict, consent-required, job-state-conflict, or pipeline-not-ready.", body = RediscoveryAddConflict, content_type = "application/problem+json"),
        (status = 410, description = "candidate-anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid input.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn add_rediscovery_suggestion() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/rediscovery-suggestions/{suggestion_id}/dismiss", tag = "talent-pool",
    operation_id = "dismissRediscoverySuggestion",
    description = "Contract preview. Dismisses a suggestion of the job's current run. Requires applications.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("suggestion_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The dismissed suggestion.", body = RediscoverySuggestion),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "not-found: also when a consent the suggestion was made under is no longer the active one.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "conflict: not `suggested`, or not of the job's current run.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn dismiss_rediscovery_suggestion() {}

#[derive(OpenApi)]
#[openapi(
    paths(
        get_job_rediscovery,
        get_rediscovery_add_plan,
        add_rediscovery_suggestion,
        dismiss_rediscovery_suggestion,
    ),
    components(schemas(
        StructuredSearchFilter,
        TalentSearchResult,
        MatchJustification,
        NaturalSearchResult,
        TalentRediscoveryRun,
        RediscoverySuggestion,
        JobPreferences,
        CandidateContact,
        TalentKeyLookupResult,
    ))
)]
struct TalentPoolContract;

/// Adds the unserved operations, marked `x-contract-only`, and the shared schemas.
pub(crate) fn add_to(document: &mut utoipa::openapi::OpenApi) {
    let mut preview = TalentPoolContract::openapi();
    for path in preview.paths.paths.values_mut() {
        for operation in [&mut path.get, &mut path.post].into_iter().flatten() {
            operation.extensions = Some(
                [("x-contract-only", serde_json::Value::Bool(true))]
                    .into_iter()
                    .collect(),
            );
        }
    }
    document.merge(preview);
}

impl From<ats_core::candidates::identity::KeyKind> for TalentKeyKind {
    fn from(kind: ats_core::candidates::identity::KeyKind) -> Self {
        use ats_core::candidates::identity::KeyKind;
        match kind {
            KeyKind::Email => Self::Email,
            KeyKind::Phone => Self::Phone,
            KeyKind::TaxId => Self::TaxId,
            KeyKind::LinkedinUrl => Self::LinkedinUrl,
        }
    }
}
