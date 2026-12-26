//! The talent pool search (talent-pool-search-and-rediscovery spec §§6.3 and 7.2). The request
//! is validated and normalized here; `ats_core::talent::page` runs it.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Extension, State};
use jiff::tz::TimeZone;

use ats_core::ai::{AiCallContext, LlmError, LlmGateway};
use ats_core::auth::permissions::UnitPermission;
use ats_core::country_packs::{CountryCode, CountryPackRegistry, DistanceUnit, Severity};
use ats_core::extensions::pii::PiiField;
use ats_core::ids::CandidateId;
use ats_core::jobs::guardrail::Finding;
use ats_core::privacy::ai_audit::TalentSearchKind;
use ats_core::privacy::audit::TraceId;
use ats_core::talent::canonical_text;
use ats_core::talent::lookup::{LookupError, LookupRequest, TalentLookup};
use ats_core::talent::natural::{self, HeldQuery, Interpretation, NoteCode, PayPeriod};
use ats_core::talent::page::{
    Contact, Hit, LocationFilter, Page, PageRequest, PayFilter, SearchError, SearchFilter,
    SemanticUse, TalentSearch, take_natural_search,
};
use ats_core::talent::protected::{
    PROTECTED_TERM, ProtectedTerm, protected_terms, without_protected_terms,
};
use ats_core::talent::query::{Refusal, screen_plain_words};
use ats_core::talent::query_embedding::QueryEmbeddings;

use crate::app::AppState;
use crate::auth::BusinessUnitScope;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::resume_matching_contract::DistanceUnit as UnitName;
use crate::routes::auth::trace_id;
use crate::routes::candidates::pii_field;
use crate::routes::jobs::{RuleCategoryName, SalaryPeriodName, SeverityName};
use crate::routes::masking::PersonMasker;
use crate::talent_pool_contract::{
    CandidateContact, MatchJustification, NaturalSearchRequest, NaturalSearchResult,
    SearchInterpretation, StructuredSearchFilter, TalentCompensationFilter, TalentDistance,
    TalentExperienceFilter, TalentKeyKind, TalentKeyLookup, TalentKeyLookupResult, TalentKeyMatch,
    TalentLocationFilter, TalentMatchedSkill, TalentNoteCode, TalentPosition,
    TalentPreferenceMatch, TalentPreferences, TalentSearchFinding, TalentSearchItem,
    TalentSearchNote, TalentSearchRequest, TalentSearchResult, TalentSemanticMatch,
    TalentSemanticUse, TalentSkillChip, TalentTextMatch,
};

const MAX_KEY_CHARS: usize = 320;
const DEFAULT_LIMIT: u32 = 25;
const MAX_LIMIT: u32 = 50;
const MAX_TEXT_CHARS: usize = 500;
const MAX_CHIP_CHARS: usize = 120;
const MAX_CHIPS: usize = 10;
const MAX_CONTRACT_TYPES: usize = 10;
const MAX_YEARS: u32 = 50;
const MAX_RADIUS: u32 = 500;
const MAX_PAY_CENTS: i64 = 100_000_000_000;
const KM_PER_MILE: f64 = 1.609_344;

const EXPERIENCE_CAP: &str = "talent_search.experience_cap";
const COUNTRY_WITHOUT_PLACE: &str = "talent_search.country_without_place";

/// Searches the talent pool of one business unit.
///
/// Needs a user session and `candidates.pii.read` in the unit. Ranks the candidates who gave both
/// the talent pool and the AI scoring consent. Every candidate returned gets an AI audit entry.
/// At most 60 searches per user per minute.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/talent-pool/search",
    tag = "talent-pool",
    operation_id = "searchTalentPool",
    params(("business_unit_id" = String, Path, format = "uuid")),
    request_body = TalentSearchRequest,
    responses(
        (status = 200, description = "Success.", body = TalentSearchResult),
        (status = 400, description = "Malformed Request: the body is not JSON, or the cursor does not open.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: an API key, or no `candidates.pii.read` in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn search_talent_pool(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    request_id: Option<Extension<RequestId>>,
    ApiJson(request): ApiJson<TalentSearchRequest>,
) -> Result<Json<TalentSearchResult>, ApiError> {
    scope.ctx.require_user_session()?;
    let found = search_unit(&state, &scope, request, trace_id(&request_id)).await?;
    Ok(Json(found))
}

/// The search of one unit as `scope`'s caller, for the route and `ats_search_talent_pool`. The
/// caller has already made sure that the principal is a user.
pub(crate) async fn search_unit(
    state: &AppState,
    scope: &BusinessUnitScope,
    request: TalentSearchRequest,
    request_id: &str,
) -> Result<TalentSearchResult, ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::CandidatesPiiRead)?;
    let country = CountryCode::parse(&scope.business_unit.country_code)
        .ok_or_else(|| ApiError::internal("a business unit holds an unknown country code"))?;
    let filter = normalized(&request, country, scope.business_unit.distance_unit)?;

    let page = service(state)
        .search(page_request(scope, country, &request, &filter, request_id))
        .await
        .map_err(|error| refusal(error, state))?;
    Ok(result(scope, state, &filter, page))
}

fn service(state: &AppState) -> TalentSearch {
    TalentSearch {
        pool: state.pool.clone(),
        embeddings: QueryEmbeddings {
            pool: state.pool.clone(),
            ai: state.talent_ai.clone(),
            lock_timeout: state.lock_timeout,
        },
        geocoder: state.geocoder.clone(),
        settings: state.talent_search.clone(),
        clock: state.clock.clone(),
        lock_timeout: state.lock_timeout,
    }
}

fn page_request<'a>(
    scope: &BusinessUnitScope,
    country: CountryCode,
    request: &'a TalentSearchRequest,
    filter: &'a SearchFilter,
    request_id: &str,
) -> PageRequest<'a> {
    PageRequest {
        organization_id: scope.ctx.organization_id,
        business_unit_id: scope.business_unit.id,
        country,
        distance_unit: scope.business_unit.distance_unit,
        actor: scope.ctx.actor(),
        semantic_text: &request.semantic_text,
        filter,
        cursor: request.cursor.as_deref(),
        limit: request.limit.unwrap_or(DEFAULT_LIMIT),
        request_id: request_id.to_owned(),
        trace_id: TraceId::parse(request_id),
    }
}

/// Searches the talent pool of one business unit with a query in plain words.
///
/// Needs a user session and `candidates.pii.read` in the unit. The unit's LLM provider translates
/// the words into the filter of the structured search; it receives no candidate data and no run
/// of two or more digits. The server validates the answer, then runs the structured search, so
/// every candidate returned gets an AI audit entry. At most 20 searches per user per minute.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/talent-pool/natural-search",
    tag = "talent-pool",
    operation_id = "searchTalentPoolInPlainWords",
    params(("business_unit_id" = String, Path, format = "uuid")),
    request_body = NaturalSearchRequest,
    responses(
        (status = 200, description = "Success.", body = NaturalSearchResult),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: an API key, or no `candidates.pii.read` in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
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
pub async fn search_talent_pool_in_plain_words(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    request_id: Option<Extension<RequestId>>,
    ApiJson(request): ApiJson<NaturalSearchRequest>,
) -> Result<Json<NaturalSearchResult>, ApiError> {
    scope.ctx.require_user_session()?;
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::CandidatesPiiRead)?;
    let country = CountryCode::parse(&scope.business_unit.country_code)
        .ok_or_else(|| ApiError::internal("a business unit holds an unknown country code"))?;
    check_fields(&request)?;
    take_natural_search(
        &state.pool,
        scope.ctx.organization_id,
        scope.ctx.actor(),
        state.clock.now(),
    )
    .await?
    .map_err(|retry_after| ApiError::RateLimited { retry_after })?;

    // The key check and the guardrail come before anything is sent (spec §7.3 step 1).
    let warnings =
        screen_plain_words(&request.query, country).map_err(|refused| match refused {
            Refusal::IdentityKey(keys) => refusal(SearchError::IdentityKey(keys), &state),
            Refusal::Blocked(findings) => refusal(SearchError::Blocked(findings), &state),
        })?;
    let gateway = state.llm_gateway.clone().ok_or(ApiError::AiNotConfigured)?;
    let canonical = canonical_text(&request.query);
    // The gateway must never cut the text after the scan (spec §6.2).
    if canonical.chars().count() > gateway.settings().max_untrusted_input_chars {
        return Err(ApiError::Validation(vec![FieldError::new(
            "/query",
            "This query is too long.",
        )]));
    }

    let held = Arc::new(HeldQuery::new(canonical));
    let mut interpretation = translate(&state, &scope, country, gateway, held, &request_id).await?;
    // Found in the words as typed, so the recruiter is told also of one the model left out.
    let typed: Vec<ProtectedTerm> = protected_terms(&request.query)
        .into_iter()
        .map(|term| term.in_field("/query"))
        .collect();
    // A chip of only such words is dropped (spec §7.3 step 4).
    interpretation
        .skills
        .retain(|name| !without_protected_terms(name).is_empty());

    let structured = TalentSearchRequest {
        semantic_text: interpretation.semantic_text.clone(),
        filter: structured_filter(&interpretation),
        cursor: None,
        limit: request.limit,
    };
    let filter = normalized(&structured, country, scope.business_unit.distance_unit)?;
    if !typed.is_empty() && without_protected_terms(&request.query).is_empty() && filter.is_empty()
    {
        return Err(refusal(SearchError::OnlyProtectedTerms(typed), &state));
    }
    let page = service(&state)
        .run(
            page_request(&scope, country, &structured, &filter, trace_id(&request_id)),
            TalentSearchKind::Natural,
        )
        .await
        .map_err(|error| refusal(error, &state))?;

    let mut answer = result(&scope, &state, &filter, page);
    // A phrase that the translation repeats is reported once.
    // The translation may differ from the query in capitals, spacing and hidden characters.
    let words = |f: &TalentSearchFinding| {
        f.excerpt.as_deref().map(|excerpt| {
            let visible = canonical_text(excerpt).to_lowercase();
            visible.split_whitespace().collect::<Vec<_>>().join(" ")
        })
    };
    for warning in warnings {
        let warning = finding(warning);
        if !answer
            .findings
            .iter()
            .any(|f| f.rule_id == warning.rule_id && words(f) == words(&warning))
        {
            answer.findings.push(warning);
        }
    }
    answer
        .findings
        .extend(typed.into_iter().map(protected_finding));
    if let Some(proxy) = answer
        .findings
        .iter_mut()
        .find(|f| f.code == COUNTRY_WITHOUT_PLACE)
    {
        proxy.source_text = interpretation.location_source_text;
    }
    Ok(Json(NaturalSearchResult {
        interpretation: SearchInterpretation {
            semantic_text: structured.semantic_text,
            filter: structured.filter,
            unparsed: interpretation.unparsed,
            notes: interpretation
                .notes
                .into_iter()
                .map(|note| TalentSearchNote {
                    code: note_code(note.code),
                    pointer: note.pointer,
                })
                .collect(),
        },
        result: answer,
    }))
}

fn check_fields(request: &NaturalSearchRequest) -> Result<(), ApiError> {
    let mut errors = Vec::new();
    if request.query.trim().is_empty() || request.query.chars().count() > MAX_TEXT_CHARS {
        errors.push(FieldError::new("/query", "Use 1 to 500 characters."));
    }
    if request
        .limit
        .is_some_and(|limit| !(1..=MAX_LIMIT).contains(&limit))
    {
        errors.push(FieldError::new("/limit", "Use a number from 1 to 50."));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(ApiError::Validation(errors))
    }
}

/// One call of the provider, then the server's validation of its answer.
async fn translate(
    state: &AppState,
    scope: &BusinessUnitScope,
    country: CountryCode,
    gateway: LlmGateway,
    held: Arc<HeldQuery>,
    request_id: &Option<Extension<RequestId>>,
) -> Result<Interpretation, ApiError> {
    let ctx = AiCallContext {
        organization_id: scope.ctx.organization_id.as_uuid(),
        purpose: natural::PURPOSE,
        request_id: trace_id(request_id).to_owned(),
    };
    let unit = natural::UnitContext {
        country,
        currency: scope.business_unit.currency_code.clone(),
        distance_unit: scope.business_unit.distance_unit,
        today: state.clock.now().to_zoned(TimeZone::UTC).date(),
    };
    let call = natural::request(&held, &unit);
    // Detached, so a dropped request still records what the gateway spent.
    let answer = tokio::spawn(async move { gateway.complete(&ctx, call).await })
        .await
        .map_err(ApiError::service_unavailable)?
        .map_err(|error| match error {
            LlmError::NotConfigured => ApiError::AiNotConfigured,
            LlmError::SchemaViolation => ApiError::Validation(vec![FieldError::with_code(
                "/query",
                "talent_search.translation_invalid",
                "This query could not be read. Try other words.",
            )]),
            error => error.into(),
        })?;
    let geocoder = state.geocoder.clone();
    Ok(natural::resolve(
        &held,
        answer.value,
        country,
        |country, code| geocoder.locate(country, code).is_some(),
    ))
}

fn structured_filter(found: &Interpretation) -> StructuredSearchFilter {
    StructuredSearchFilter {
        skills: found
            .skills
            .iter()
            .map(|name| TalentSkillChip { name: name.clone() })
            .collect(),
        experience: (found.min_years.is_some() || found.max_years.is_some()).then_some(
            TalentExperienceFilter {
                min_years: found.min_years,
                max_years: found.max_years,
            },
        ),
        location: found.location.as_ref().map(|place| TalentLocationFilter {
            country_code: place.country_code.clone(),
            postal_code: place.postal_code.clone(),
            radius: place.radius,
        }),
        compensation: found
            .compensation
            .as_ref()
            .map(|pay| TalentCompensationFilter {
                max_cents: pay.max_cents,
                currency: pay.currency.clone(),
                period: match pay.period {
                    PayPeriod::Year => SalaryPeriodName::Year,
                    PayPeriod::Month => SalaryPeriodName::Month,
                    PayPeriod::Week => SalaryPeriodName::Week,
                    PayPeriod::Day => SalaryPeriodName::Day,
                    PayPeriod::Hour => SalaryPeriodName::Hour,
                },
            }),
        contract_types: found.contract_types.clone(),
    }
}

fn note_code(code: NoteCode) -> TalentNoteCode {
    match code {
        NoteCode::ContractTypeUnknown => TalentNoteCode::ContractTypeUnknown,
        NoteCode::CurrencyUnknown => TalentNoteCode::CurrencyUnknown,
        NoteCode::PostalCodeInvalid => TalentNoteCode::PostalCodeInvalid,
        NoteCode::RadiusWithoutPostalCode => TalentNoteCode::RadiusWithoutPostalCode,
        NoteCode::RadiusClamped => TalentNoteCode::RadiusClamped,
        NoteCode::ExperienceRangeInvalid => TalentNoteCode::ExperienceRangeInvalid,
        NoteCode::NumberReferenceUnknown => TalentNoteCode::NumberReferenceUnknown,
    }
}

/// The filter in the form the statement, the cursor and the audit digest read.
fn normalized(
    request: &TalentSearchRequest,
    unit_country: CountryCode,
    unit: DistanceUnit,
) -> Result<SearchFilter, ApiError> {
    let filter: &StructuredSearchFilter = &request.filter;
    let mut errors = Vec::new();
    let mut invalid = |pointer: &str, message: &str| {
        errors.push(FieldError::new(pointer, message));
    };

    if request.semantic_text.chars().count() > MAX_TEXT_CHARS {
        invalid("/semantic_text", "Use at most 500 characters.");
    }
    if request
        .limit
        .is_some_and(|limit| !(1..=MAX_LIMIT).contains(&limit))
    {
        invalid("/limit", "Use a number from 1 to 50.");
    }
    if filter.skills.len() > MAX_CHIPS {
        invalid("/filter/skills", "Use at most 10 skills.");
    }
    for (i, skill) in filter.skills.iter().enumerate() {
        if skill.name.trim().is_empty() || skill.name.chars().count() > MAX_CHIP_CHARS {
            invalid(
                &format!("/filter/skills/{i}/name"),
                "Use 1 to 120 characters.",
            );
        }
    }

    let (min_years, max_years) = filter
        .experience
        .as_ref()
        .map_or((None, None), |e| (e.min_years, e.max_years));
    if min_years.is_some_and(|years| years > MAX_YEARS) {
        invalid("/filter/experience/min_years", "Use a number from 0 to 50.");
    }
    if max_years.is_some_and(|years| years > MAX_YEARS) {
        invalid("/filter/experience/max_years", "Use a number from 0 to 50.");
    }
    if min_years.zip(max_years).is_some_and(|(min, max)| min > max) {
        invalid(
            "/filter/experience",
            "The minimum is greater than the maximum.",
        );
    }

    let mut location_country = None;
    let mut location = None;
    if let Some(stated) = &filter.location {
        location_country = CountryCode::parse(&stated.country_code);
        if location_country.is_none() {
            invalid("/filter/location/country_code", "Unknown country code.");
        }
        let postal_code = stated
            .postal_code
            .as_deref()
            .map(str::trim)
            .filter(|code| !code.is_empty());
        if let Some(radius) = stated.radius {
            if !(1..=MAX_RADIUS).contains(&radius) {
                invalid("/filter/location/radius", "Use a number from 1 to 500.");
            }
            if postal_code.is_none() {
                invalid("/filter/location/radius", "A radius needs a postal code.");
            }
        }
        if let Some(country) = location_country {
            location = Some(LocationFilter {
                country_code: country.as_str().to_owned(),
                postal_code: postal_code.map(|code| {
                    CountryPackRegistry::normalize_postal_code(country, code)
                        .unwrap_or_else(|| code.to_owned())
                }),
                radius_km: stated.radius.map(|radius| match unit {
                    DistanceUnit::Km => f64::from(radius),
                    DistanceUnit::Mi => f64::from(radius) * KM_PER_MILE,
                }),
            });
        }
    }

    if let Some(pay) = &filter.compensation {
        if !(0..=MAX_PAY_CENTS).contains(&pay.max_cents) {
            invalid(
                "/filter/compensation/max_cents",
                "This amount is out of range.",
            );
        }
        if pay.currency.len() != 3 || !pay.currency.bytes().all(|b| b.is_ascii_uppercase()) {
            invalid(
                "/filter/compensation/currency",
                "Use a three-letter currency code.",
            );
        }
    }

    if filter.contract_types.len() > MAX_CONTRACT_TYPES {
        invalid("/filter/contract_types", "Use at most 10 contract types.");
    }
    let known = CountryPackRegistry::contract_types(location_country.unwrap_or(unit_country));
    for (i, id) in filter.contract_types.iter().enumerate() {
        if !known.iter().any(|kind| kind.id == id) {
            invalid(
                &format!("/filter/contract_types/{i}"),
                "This country has no such contract type.",
            );
        }
    }

    if !errors.is_empty() {
        return Err(ApiError::Validation(errors));
    }
    let years = |years: Option<u32>| years.and_then(|y| i32::try_from(y).ok());
    Ok(SearchFilter {
        skills: filter.skills.iter().map(|s| s.name.clone()).collect(),
        min_years: years(min_years),
        max_years: years(max_years),
        location,
        compensation: filter.compensation.as_ref().map(|pay| PayFilter {
            max_cents: pay.max_cents,
            currency: pay.currency.clone(),
            periods_per_year: match pay.period {
                SalaryPeriodName::Year => 1,
                SalaryPeriodName::Month => 12,
                SalaryPeriodName::Week => 52,
                SalaryPeriodName::Day => 260,
                SalaryPeriodName::Hour => 2_080,
            },
        }),
        contract_types: filter.contract_types.clone(),
    })
}

fn refusal(error: SearchError, state: &AppState) -> ApiError {
    let invalid = |pointer: &str, code: &str, message: &str| {
        ApiError::Validation(vec![FieldError::with_code(pointer, code, message)])
    };
    match error {
        SearchError::IdentityKey(keys) => ApiError::Validation(
            keys.into_iter()
                .map(|key| {
                    let mut error = FieldError::with_code(
                        key.pointer,
                        "talent_search.query_holds_identity_key",
                        "A search cannot hold a contact detail or a tax ID. Look it up instead.",
                    );
                    error.start = Some(key.run.start);
                    error.end = Some(key.run.end);
                    error.key_kind = Some(TalentKeyKind::from(key.run.kind));
                    error
                })
                .collect(),
        ),
        SearchError::Blocked(findings) => ApiError::Validation(
            findings
                .into_iter()
                .filter(|finding| finding.severity == Severity::Block)
                .map(|finding| {
                    let mut error = FieldError::with_code(
                        finding.pointer.clone(),
                        "talent_search.query_blocked",
                        "A search cannot use this phrase.",
                    );
                    error.rule_id = Some(finding.rule_id.to_owned());
                    error.start = finding.text.as_ref().map(|t| offset(t.start));
                    error.end = finding.text.as_ref().map(|t| offset(t.end));
                    error
                })
                .collect(),
        ),
        SearchError::OnlyProtectedTerms(terms) => ApiError::Validation(
            terms
                .into_iter()
                .map(|term| {
                    let mut error = FieldError::with_code(
                        term.pointer,
                        "talent_search.query_blocked",
                        "A search cannot be only words for sex or age.",
                    );
                    error.rule_id = Some(PROTECTED_TERM.to_owned());
                    error.start = Some(offset(term.start));
                    error.end = Some(offset(term.end));
                    error
                })
                .collect(),
        ),
        SearchError::EmptyQuery => invalid(
            "",
            "talent_search.empty_query",
            "Enter a search text or a filter.",
        ),
        SearchError::PostalCodeUnknown => invalid(
            "/filter/location/postal_code",
            "talent_search.postal_code_unknown",
            "This postal code is not known.",
        ),
        SearchError::Cursor => ApiError::MalformedRequest,
        SearchError::RateLimited(retry_after) => ApiError::RateLimited { retry_after },
        // Every attempt met a changed consent: retry after a second, and say nothing more.
        SearchError::Busy => ApiError::lock_timeout(std::time::Duration::from_secs(1)),
        // A lock or a statement over its time (ADR 0012 section 3).
        SearchError::Database(
            ats_core::db::DbError::LockTimeout | ats_core::db::DbError::BudgetExceeded,
        ) => ApiError::lock_timeout(state.lock_timeout),
        SearchError::Database(error) => error.into(),
        SearchError::Seal(error) => ApiError::internal(error),
        SearchError::Audit(error) => ApiError::internal(error),
    }
}

fn offset(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn finding(finding: Finding) -> TalentSearchFinding {
    let code = finding.code();
    let (start, end, excerpt) = match finding.text {
        Some(text) => (
            Some(offset(text.start)),
            Some(offset(text.end)),
            Some(text.excerpt),
        ),
        None => (None, None, None),
    };
    TalentSearchFinding {
        rule_id: finding.rule_id.to_owned(),
        severity: finding.severity.into(),
        category: finding.category.into(),
        code,
        legal_reference: Some(finding.legal_reference.to_owned()),
        pointer: finding.pointer,
        start,
        end,
        excerpt,
        source_text: None,
    }
}

fn protected_finding(term: ProtectedTerm) -> TalentSearchFinding {
    TalentSearchFinding {
        rule_id: PROTECTED_TERM.to_owned(),
        severity: SeverityName::Warn,
        category: term.category.into(),
        code: PROTECTED_TERM.to_owned(),
        legal_reference: None,
        pointer: term.pointer,
        start: Some(offset(term.start)),
        end: Some(offset(term.end)),
        excerpt: Some(term.excerpt),
        source_text: None,
    }
}

fn result(
    scope: &BusinessUnitScope,
    state: &AppState,
    filter: &SearchFilter,
    page: Page,
) -> TalentSearchResult {
    let masker = PersonMasker {
        masker: state.extensions.pii_masker.as_ref(),
        viewer: scope.ctx.viewer(),
        business_unit: scope.business_unit.id,
    };
    let mut findings: Vec<TalentSearchFinding> = page.warnings.into_iter().map(finding).collect();
    findings.extend(page.protected.into_iter().map(protected_finding));
    // Proxies for a protected characteristic, which follow no single law (spec §7.2).
    let proxy = |code: &str, category, pointer: &str| TalentSearchFinding {
        rule_id: code.to_owned(),
        severity: SeverityName::Warn,
        category,
        code: code.to_owned(),
        legal_reference: None,
        pointer: pointer.to_owned(),
        start: None,
        end: None,
        excerpt: None,
        source_text: None,
    };
    if filter.max_years.is_some() {
        findings.push(proxy(
            EXPERIENCE_CAP,
            RuleCategoryName::Age,
            "/filter/experience/max_years",
        ));
    }
    if filter
        .location
        .as_ref()
        .is_some_and(|location| location.radius_km.is_none())
    {
        findings.push(proxy(
            COUNTRY_WITHOUT_PLACE,
            RuleCategoryName::NationalOriginOrCitizenship,
            "/filter/location/country_code",
        ));
    }

    TalentSearchResult {
        semantic: match page.semantic {
            SemanticUse::Used => TalentSemanticUse::Used,
            SemanticUse::Unavailable => TalentSemanticUse::Unavailable,
            SemanticUse::NotRequested => TalentSemanticUse::NotRequested,
        },
        findings,
        total: page.total,
        items: page
            .hits
            .into_iter()
            .map(|hit| item(&masker, scope.business_unit.distance_unit, hit))
            .collect(),
        next_cursor: page.next_cursor,
    }
}

fn item(masker: &PersonMasker<'_>, unit: DistanceUnit, hit: Hit) -> TalentSearchItem {
    // A viewer who may not see where a candidate lives is a restricted one (spec §7.4): no
    // skills or distance reach them. Preferences follow their own field, as on the candidate.
    let restricted = !masker.reveals(PiiField::PostalAddress);
    let preferences_hidden = !masker.reveals(PiiField::JobPreferences);
    let masked_fields = [
        ("matched_skills", restricted),
        ("distance", restricted),
        ("preferences", preferences_hidden),
    ]
    .into_iter()
    .filter(|(_, hidden)| *hidden)
    .map(|(member, _)| member.to_owned())
    .collect();
    let justification = hit.justification;
    let distance = justification
        .distance(unit)
        .filter(|_| !restricted)
        .map(|shown| TalentDistance {
            value: shown.value,
            unit: match shown.unit {
                DistanceUnit::Km => UnitName::Km,
                DistanceUnit::Mi => UnitName::Mi,
            },
        });
    let stated = |stated| {
        if stated {
            TalentPreferenceMatch::Match
        } else {
            TalentPreferenceMatch::NotStated
        }
    };
    TalentSearchItem {
        rank: hit.rank,
        candidate: contact(masker, hit.candidate_id, hit.contact),
        latest_position: hit.latest_position.map(|position| TalentPosition {
            title: position.title,
            start: position.start,
            end: position.end,
        }),
        rrf: hit.rrf,
        justification: MatchJustification {
            semantic: justification.semantic.map(|s| TalentSemanticMatch {
                rank: s.rank,
                similarity: s.similarity,
            }),
            text: justification.text_rank.map(|rank| TalentTextMatch { rank }),
            matched_skills: (!restricted).then(|| {
                justification
                    .matched_skills
                    .into_iter()
                    .map(|m| TalentMatchedSkill {
                        chip: m.chip,
                        skill: m.skill,
                        last_used: m.last_used,
                    })
                    .collect()
            }),
            experience_years: justification.experience_years,
            distance,
            preferences: (!preferences_hidden).then(|| TalentPreferences {
                pay: stated(justification.pay_stated),
                contract_type: stated(justification.contract_type_stated),
            }),
            masked_fields,
        },
    }
}

/// A candidate's contact fields as the caller may see them.
fn contact(masker: &PersonMasker<'_>, id: CandidateId, contact: Contact) -> CandidateContact {
    let mut masked_fields = Vec::new();
    let full_name = masker.optional_field(
        PiiField::FullName,
        "full_name",
        contact.full_name.as_deref(),
        &mut masked_fields,
    );
    let email = masker.optional_field(
        PiiField::Email,
        "email",
        contact.email.as_deref(),
        &mut masked_fields,
    );
    let phone = masker.optional_field(
        PiiField::Phone,
        "phone",
        contact.phone.as_deref(),
        &mut masked_fields,
    );
    let linkedin_url = masker.optional_field(
        PiiField::ProfileUrl,
        "linkedin_url",
        contact.linkedin_url.as_deref(),
        &mut masked_fields,
    );
    CandidateContact {
        id: id.as_uuid(),
        full_name: full_name.unwrap_or_default(),
        email,
        phone,
        linkedin_url,
        country_code: contact.country_code,
        // A candidate of the pool is never anonymized.
        anonymized: false,
        masked_fields,
    }
}

/// Finds the candidate of the talent pool who holds an identity key.
///
/// Needs a user session and `candidates.pii.read` in the unit. An exact lookup: a part of a key
/// finds nothing. A key the caller sees masked finds nothing either. Lookups and searches share
/// the limit of 60 per user per minute.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/talent-pool/lookup",
    tag = "talent-pool",
    operation_id = "lookupTalentByKey",
    params(("business_unit_id" = String, Path, format = "uuid")),
    request_body = TalentKeyLookup,
    responses(
        (status = 200, description = "Success.", body = TalentKeyLookupResult),
        (status = 400, description = "Malformed Request: the body is not JSON.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: an API key, or no `candidates.pii.read` in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn lookup_talent_by_key(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    request_id: Option<Extension<RequestId>>,
    ApiJson(request): ApiJson<TalentKeyLookup>,
) -> Result<Json<TalentKeyLookupResult>, ApiError> {
    scope.ctx.require_user_session()?;
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::CandidatesPiiRead)?;
    if !(1..=MAX_KEY_CHARS).contains(&request.key.chars().count()) {
        return Err(ApiError::Validation(vec![FieldError::new(
            "/key",
            "Use 1 to 320 characters.",
        )]));
    }
    let country = CountryCode::parse(&scope.business_unit.country_code)
        .ok_or_else(|| ApiError::internal("a business unit holds an unknown country code"))?;
    let masker = PersonMasker {
        masker: state.extensions.pii_masker.as_ref(),
        viewer: scope.ctx.viewer(),
        business_unit: unit,
    };
    let reads = scope
        .ctx
        .require_in(unit, UnitPermission::CandidatesRead)
        .is_ok();

    let found = TalentLookup {
        pool: &state.pool,
        digest_keys: &state.digest_keys,
        lock_timeout: state.lock_timeout,
    }
    .lookup(
        LookupRequest {
            organization_id: scope.ctx.organization_id,
            business_unit_id: unit,
            country,
            actor: scope.ctx.actor(),
            key: &request.key,
            trace_id: TraceId::parse(trace_id(&request_id)),
        },
        |kind| reads && masker.reveals(pii_field(kind)),
        state.clock.now(),
    )
    .await
    .map_err(|error| match error {
        LookupError::RateLimited(retry_after) => ApiError::RateLimited { retry_after },
        LookupError::Database(
            ats_core::db::DbError::LockTimeout | ats_core::db::DbError::BudgetExceeded,
        ) => ApiError::lock_timeout(state.lock_timeout),
        LookupError::Database(error) => error.into(),
    })?;

    Ok(Json(TalentKeyLookupResult {
        key_kinds: found
            .key_kinds
            .into_iter()
            .map(TalentKeyKind::from)
            .collect(),
        items: found
            .matches
            .into_iter()
            .map(|found| TalentKeyMatch {
                key: TalentKeyKind::from(found.key),
                candidate: contact(&masker, found.candidate_id, found.contact),
            })
            .collect(),
    }))
}
