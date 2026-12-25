//! Talent pool search contracts (talent-pool-search-and-rediscovery spec §§5.3, 6.3, 6.5,
//! 7.2–7.5), published for clients before the handlers ship. No operation here is served. The
//! rediscovery and job preference shapes are components only: their slices attach them to
//! operations.

use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};
use uuid::Uuid;

use crate::error::ProblemDetails;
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
    /// `talent_search.experience_cap`.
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

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/talent-pool/search", tag = "talent-pool",
    operation_id = "searchTalentPool",
    description = "Talent pool contract preview. User session only. Requires candidates.pii.read.",
    params(("business_unit_id" = String, Path, format = "uuid")),
    request_body = TalentSearchRequest,
    responses(
        (status = 200, description = "Success.", body = TalentSearchResult),
        (status = 400, description = "A cursor that does not open.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn search_talent_pool() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/talent-pool/lookup", tag = "talent-pool",
    operation_id = "lookupTalentByKey",
    description = "Talent pool contract preview. User session only. Requires candidates.pii.read.",
    params(("business_unit_id" = String, Path, format = "uuid")),
    request_body = TalentKeyLookup,
    responses(
        (status = 200, description = "Success.", body = TalentKeyLookupResult),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn lookup_talent_by_key() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/talent-pool/natural-search", tag = "talent-pool",
    operation_id = "searchTalentPoolInPlainWords",
    description = "Talent pool contract preview. User session only. Requires candidates.pii.read.",
    params(("business_unit_id" = String, Path, format = "uuid")),
    request_body = NaturalSearchRequest,
    responses(
        (status = 200, description = "Success.", body = NaturalSearchResult),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Ai-not-configured.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 413, description = "Payload too large.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 500, description = "Internal error.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 502, description = "The AI provider failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn search_talent_pool_in_plain_words() {}

#[derive(OpenApi)]
#[openapi(
    paths(
        search_talent_pool,
        lookup_talent_by_key,
        search_talent_pool_in_plain_words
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
        for operation in [&mut path.post].into_iter().flatten() {
            operation.extensions = Some(
                [("x-contract-only", serde_json::Value::Bool(true))]
                    .into_iter()
                    .collect(),
            );
        }
    }
    document.merge(preview);
}
