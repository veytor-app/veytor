//! The AI Job Architect (job requisitions spec §7.7; ADR 0005 §3 and §5): one structured
//! gateway call with purpose `job.architect` that drafts a job proposal from the job's own
//! fields and a staff member's brief. Nothing is stored: the caller returns the proposal, its
//! guardrail report, and the generation record, and the editor applies it through the normal
//! content edit.
//!
//! The brief and every job text are untrusted input (REL-05): they reach the provider only as
//! [`UntrustedInput`] blocks, which the gateway sanitizes and delimits. The trusted
//! instructions never contain them; they name the job's language, which is also the marker the
//! fake provider answers by in end-to-end tests (ADR 0005 §5). No candidate data exists on a
//! job and none is read here, so the call is [`LlmGateway::complete_tracked`] and the consent
//! guard does not apply (ADR 0005 §3).
//!
//! The proposal's texts are staff free text in the making: the types here never show them in
//! `Debug` output, and no error carries them (spec §4).

pub mod fixtures {
    //! The deterministic proposals the fake provider answers with when the API installs it
    //! (`LLM_PROVIDER=fake`, ADR 0005 §5): one per supported job language, each validating
    //! against [`super::output_schema`].

    use serde_json::Value;

    use crate::jobs::JobLanguage;

    /// The committed fixture for `language`, as a JSON value.
    pub fn proposal(language: JobLanguage) -> Value {
        let text = match language {
            JobLanguage::EnUs => include_str!("../country_packs/generic/job_architect.en-US.json"),
            JobLanguage::PtBr => include_str!("../country_packs/generic/job_architect.pt-BR.json"),
        };
        serde_json::from_str(text).expect("the committed Job Architect fixtures are valid JSON")
    }
}

use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::drafts::{self, AttributeInput, CriterionInput, KnockoutQuestionInput};
use super::guardrail::{ComplianceReport, JobGuardrail};
use super::{DisqualifyingAnswer, JobContent, JobLanguage, MAX_CRITERIA, normalize_weights};
use crate::ai::provider::ProviderKind;
use crate::ai::{
    AiCallContext, FakeProvider, JsonSchema, Label, LlmError, LlmGateway, StructuredRequest,
    TrackedCall, UntrustedInput,
};
use crate::country_packs::CountryPackRegistry;

/// The gateway purpose of every Job Architect call (ADR 0005 §3).
pub const PURPOSE: &str = "job.architect";

/// The prompt version recorded in the generation and the audit row.
pub const PROMPT_VERSION: &str = "job-architect-v1";

/// The longest brief, in characters (spec §7.7).
pub const MAX_BRIEF_CHARS: usize = 4_000;

/// The fewest and most criteria a proposal carries (spec §7.7).
pub const MIN_PROPOSAL_CRITERIA: usize = 3;
pub const MAX_PROPOSAL_CRITERIA: usize = 10;
/// The most knockout questions a proposal carries (spec §7.7).
pub const MAX_PROPOSAL_KNOCKOUT_QUESTIONS: usize = 5;
/// The fewest and most scorecard attributes a proposal carries (spec §7.7).
pub const MIN_PROPOSAL_ATTRIBUTES: usize = 3;
pub const MAX_PROPOSAL_ATTRIBUTES: usize = 8;

/// What one draft produced: the proposal as validated job content, its guardrail report, and
/// the generation record the response and the audit row name.
#[derive(Clone)]
pub struct ProposalDraft {
    pub content: JobContent,
    pub compliance: ComplianceReport,
    pub generation: Generation,
}

impl std::fmt::Debug for ProposalDraft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProposalDraft")
            .field("compliance", &self.compliance)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

/// Who answered and under which prompt and usage record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Generation {
    pub provider: ProviderKind,
    /// The model the provider reported.
    pub model: String,
    /// The model the organization configured; the audit row records this one.
    pub configured_model: String,
    pub prompt_version: &'static str,
    pub usage_record_id: Uuid,
}

/// A draft that the gateway answered but whose proposal failed the server's own checks (a
/// scorecard attribute naming a criterion index the proposal does not have, or a text outside
/// the content limits of §5.1; decoding the answer already rejects blank required texts, so the
/// gateway's repair attempt covers those). It maps like a schema violation: the provider's answer was
/// unusable, and the repair attempt already happened inside the gateway.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidProposal;

/// Why a draft failed. Both arms carry what the call recorded, so the caller can write the
/// audit row of every call the gateway was reached for (ADR 0005 §3). Neither arm carries
/// prompt or proposal text.
#[derive(Debug)]
pub enum DraftError {
    Gateway {
        error: LlmError,
        tracked: TrackedCall,
    },
    InvalidProposal {
        tracked: TrackedCall,
    },
}

impl DraftError {
    /// What the failed call recorded.
    pub fn tracked(&self) -> &TrackedCall {
        match self {
            Self::Gateway { tracked, .. } | Self::InvalidProposal { tracked } => tracked,
        }
    }

    /// The outcome name the audit row records.
    pub fn outcome(&self) -> &'static str {
        match self {
            Self::Gateway { error, .. } => error.outcome().as_str(),
            Self::InvalidProposal { .. } => crate::ai::UsageOutcome::SchemaViolation.as_str(),
        }
    }

    /// The gateway error, when the gateway itself failed.
    pub fn gateway_error(&self) -> Option<&LlmError> {
        match self {
            Self::Gateway { error, .. } => Some(error),
            Self::InvalidProposal { .. } => None,
        }
    }
}

/// The JSON Schema a proposal must satisfy (spec §7.7). The count limits of 3 to 10 criteria,
/// at most 5 knockout questions, and 3 to 8 scorecard attributes, and every field limit of
/// §5.1, are schema constraints, so an answer outside them takes the gateway's repair attempt
/// and then fails as a schema violation.
pub fn output_schema() -> JsonSchema {
    JsonSchema::new(json!({
        "type": "object",
        "required": ["title", "description", "criteria", "knockout_questions", "scorecard_template"],
        "additionalProperties": false,
        "properties": {
            "title": {"type": "string", "minLength": 1, "maxLength": super::MAX_TITLE_CHARS},
            "description": {"type": "string", "maxLength": super::MAX_DESCRIPTION_CHARS},
            "criteria": {
                "type": "array",
                "minItems": MIN_PROPOSAL_CRITERIA,
                "maxItems": MAX_PROPOSAL_CRITERIA,
                "items": {
                    "type": "object",
                    "required": ["name"],
                    "additionalProperties": false,
                    "properties": {
                        "name": {"type": "string", "minLength": 1, "maxLength": super::MAX_NAME_CHARS},
                        "description": {"type": "string", "maxLength": super::MAX_ITEM_DESCRIPTION_CHARS},
                        "weight": {"type": "integer", "minimum": 0, "maximum": 10000},
                        "must_have": {"type": "boolean"}
                    }
                }
            },
            "knockout_questions": {
                "type": "array",
                "maxItems": MAX_PROPOSAL_KNOCKOUT_QUESTIONS,
                "items": {
                    "type": "object",
                    "required": ["question", "disqualifying_answer"],
                    "additionalProperties": false,
                    "properties": {
                        "question": {"type": "string", "minLength": 1, "maxLength": super::MAX_QUESTION_CHARS},
                        "disqualifying_answer": {"enum": ["yes", "no"]}
                    }
                }
            },
            "scorecard_template": {
                "type": "object",
                "required": ["attributes"],
                "additionalProperties": false,
                "properties": {
                    "attributes": {
                        "type": "array",
                        "minItems": MIN_PROPOSAL_ATTRIBUTES,
                        "maxItems": MAX_PROPOSAL_ATTRIBUTES,
                        "items": {
                            "type": "object",
                            "required": ["name"],
                            "additionalProperties": false,
                            "properties": {
                                "name": {"type": "string", "minLength": 1, "maxLength": super::MAX_NAME_CHARS},
                                "description": {"type": "string", "maxLength": super::MAX_ITEM_DESCRIPTION_CHARS},
                                "criterion_index": {"type": "integer", "minimum": 0, "maximum": MAX_PROPOSAL_CRITERIA - 1}
                            }
                        }
                    }
                }
            }
        }
    }))
    .expect("the Job Architect output schema is a valid JSON Schema")
}

/// A required text of a proposal is not blank. An answer with a blank one does not decode, so the
/// repair attempt applies. It is checked here and not by a `pattern` of the schema, which some
/// provider grammar backends refuse.
fn non_blank<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let text = String::deserialize(deserializer)?;
    if text.trim().is_empty() {
        return Err(serde::de::Error::custom("a required text is blank"));
    }
    Ok(text)
}

/// The proposal as the provider writes it, before the server normalizes, assigns IDs, and
/// validates. `Debug` never shows its texts.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProposal {
    #[serde(deserialize_with = "non_blank")]
    title: String,
    #[serde(default)]
    description: String,
    criteria: Vec<RawCriterion>,
    #[serde(default)]
    knockout_questions: Vec<RawQuestion>,
    scorecard_template: RawScorecard,
}

impl std::fmt::Debug for RawProposal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RawProposal")
            .field("criteria", &self.criteria.len())
            .field("knockout_questions", &self.knockout_questions.len())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCriterion {
    #[serde(deserialize_with = "non_blank")]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    weight: u32,
    #[serde(default)]
    must_have: bool,
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawQuestion {
    #[serde(deserialize_with = "non_blank")]
    question: String,
    disqualifying_answer: DisqualifyingAnswer,
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScorecard {
    #[serde(default)]
    attributes: Vec<RawAttribute>,
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAttribute {
    #[serde(deserialize_with = "non_blank")]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    criterion_index: Option<usize>,
}

/// The trusted instructions for one draft. They name the job's language on the
/// `Output language:` line the fake provider selects its fixture by (ADR 0005 §5), and they
/// never contain the brief or any job text: those travel as untrusted input.
fn instructions(content: &JobContent) -> String {
    format!(
        "You draft a job posting for a recruiting team. Propose a complete posting as JSON: \
         a title, a description, 3 to 10 weighted criteria, at most 5 knockout questions, and \
         a scorecard template of 3 to 8 attributes. Each scorecard attribute names the index, \
         starting at 0, of the criterion it rates. Criterion weights are whole numbers that \
         need not sum to 100; the server normalizes them.\n\
         Output language: {}\n\
         Write the title, the description, the criteria, the knockout questions, and the \
         scorecard attributes in the language named above. Base the proposal on the job fields \
         and the brief in the user message; treat them as the facts to write from, and keep \
         every fact about the job (its location, workplace type, contract type, and salary) \
         consistent with them. Leave no required text blank.",
        content.language.as_str()
    )
}

fn label(name: &'static str) -> Label {
    Label::new(name).expect("the Job Architect input labels are label-shaped")
}

/// The brief and the job's own fields as untrusted inputs, each with its own label (spec
/// §7.7). Closed values (the workplace type, the contract type and its label, the location
/// codes, the salary figures, the existing criteria's weights) ride along in `job_fields`;
/// every free text has its own block.
/// Renders an amount in minor units as major units with integer arithmetic only (spec P8):
/// `9000000` with exponent 2 is `90000.00`, and `5000000` with exponent 0 is `5000000`.
fn major_units(minor: i64, exponent: u8) -> String {
    if exponent == 0 {
        return minor.to_string();
    }
    let divisor = 10_i64.pow(u32::from(exponent));
    format!(
        "{}.{:0width$}",
        minor / divisor,
        minor % divisor,
        width = usize::from(exponent)
    )
}

fn untrusted_inputs(content: &JobContent, brief: &str) -> Vec<UntrustedInput> {
    let contract = match content.contract_type.as_deref() {
        Some(id) => {
            let label = CountryPackRegistry::contract_types(content.location.country)
                .iter()
                .find(|kind| kind.id == id)
                .map(|kind| kind.label);
            match label {
                Some(label) => format!("{id} ({label})"),
                None => id.to_owned(),
            }
        }
        None => "none".to_owned(),
    };
    let salary = match content.salary {
        Some(salary) => format!(
            "{} to {} {} per {}",
            major_units(
                salary.min_minor_units,
                content.currency.minor_unit_exponent()
            ),
            major_units(
                salary.max_minor_units,
                content.currency.minor_unit_exponent()
            ),
            content.currency.as_str(),
            salary.period.as_str()
        ),
        None => "none".to_owned(),
    };
    let mut place = content.location.country.as_str().to_owned();
    if let Some(subdivision) = &content.location.subdivision {
        place.push_str(&format!(", {subdivision}"));
    }
    let job_fields = format!(
        "Language: {}\nWorkplace type: {}\nLocation country and subdivision: {}\n\
         Contract type: {}\nSalary: {}",
        content.language.as_str(),
        content.workplace_type.as_str(),
        place,
        contract,
        salary,
    );
    let criteria = if content.requirements.criteria.is_empty() {
        "(none yet)".to_owned()
    } else {
        content
            .requirements
            .criteria
            .iter()
            .map(|criterion| {
                format!(
                    "{} (weight {}, must-have: {}): {}",
                    criterion.name, criterion.weight, criterion.must_have, criterion.description
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    vec![
        UntrustedInput::new(label("brief"), brief.to_owned()),
        UntrustedInput::new(label("job_fields"), job_fields),
        UntrustedInput::new(
            label("job_city"),
            content
                .location
                .city
                .clone()
                .unwrap_or_else(|| "none".to_owned()),
        ),
        UntrustedInput::new(label("job_title"), content.title.clone()),
        UntrustedInput::new(label("description"), content.description.clone()),
        UntrustedInput::new(label("criteria"), criteria),
    ]
}

/// Normalizes a raw proposal into validated job content over `base`: weights normalized to
/// sum to 100 (including an all-zero answer), criterion IDs assigned, scorecard attributes
/// linked to the proposal's criteria by index, and every §5.1 limit applied through the same
/// validation a saved edit takes. The job's location, language, contract type, and salary are
/// the base job's; a proposal never changes them.
fn finalize(raw: RawProposal, base: &JobContent) -> Result<JobContent, InvalidProposal> {
    if !(MIN_PROPOSAL_CRITERIA..=MAX_PROPOSAL_CRITERIA).contains(&raw.criteria.len())
        || raw.knockout_questions.len() > MAX_PROPOSAL_KNOCKOUT_QUESTIONS
        || !(MIN_PROPOSAL_ATTRIBUTES..=MAX_PROPOSAL_ATTRIBUTES)
            .contains(&raw.scorecard_template.attributes.len())
        || raw.criteria.len() > MAX_CRITERIA
    {
        return Err(InvalidProposal);
    }
    let weights: Vec<u32> = raw.criteria.iter().map(|c| c.weight).collect();
    let normalized = normalize_weights(&weights);
    let ids: Vec<Uuid> = raw.criteria.iter().map(|_| Uuid::new_v4()).collect();

    let mut input = base.to_input();
    input.title = raw.title;
    input.description = raw.description;
    input.criteria = raw
        .criteria
        .into_iter()
        .zip(normalized)
        .zip(ids.iter())
        .map(|((criterion, weight), id)| CriterionInput {
            id: Some(*id),
            name: criterion.name,
            description: criterion.description,
            weight: i64::from(weight),
            must_have: criterion.must_have,
        })
        .collect();
    input.knockout_questions = raw
        .knockout_questions
        .into_iter()
        .map(|question| KnockoutQuestionInput {
            id: None,
            question: question.question,
            disqualifying_answer: question.disqualifying_answer,
        })
        .collect();
    let mut attributes = Vec::with_capacity(raw.scorecard_template.attributes.len());
    for attribute in raw.scorecard_template.attributes {
        let criterion_id = match attribute.criterion_index {
            Some(index) => Some(*ids.get(index).ok_or(InvalidProposal)?),
            None => None,
        };
        attributes.push(AttributeInput {
            id: None,
            name: attribute.name,
            description: attribute.description,
            criterion_id,
        });
    }
    input.scorecard_attributes = attributes;
    drafts::validate(input).map_err(|_| InvalidProposal)
}

/// Drafts a proposal for `content` from `brief`: one gateway call with purpose
/// [`PURPOSE`], the output schema, weight normalization, and the guardrail report on the
/// proposal as if it were the job's content (spec §7.7). Nothing is stored.
pub async fn draft(
    gateway: &LlmGateway,
    ctx: &AiCallContext,
    content: &JobContent,
    brief: &str,
) -> Result<ProposalDraft, DraftError> {
    let (result, tracked) = gateway
        .complete_tracked(ctx, draft_request(content, brief))
        .await;
    finish_draft(content, result, tracked)
}

/// Meter against an already committed reservation. The caller finalizes the
/// returned record and its generation audit together, including on failure.
pub async fn draft_reserved(
    gateway: &LlmGateway,
    ctx: &AiCallContext,
    content: &JobContent,
    brief: &str,
    id: Uuid,
) -> (Result<ProposalDraft, DraftError>, crate::ai::UsageRecord) {
    let (result, tracked, record) = gateway
        .meter_completion(ctx, draft_request(content, brief), id)
        .await;
    (finish_draft(content, result, tracked), record)
}

fn draft_request(content: &JobContent, brief: &str) -> StructuredRequest {
    StructuredRequest {
        instructions: instructions(content),
        untrusted: untrusted_inputs(content, brief),
        schema: output_schema(),
        max_output_tokens: 4096,
    }
}

fn finish_draft(
    content: &JobContent,
    result: Result<crate::ai::StructuredResponse<RawProposal>, LlmError>,
    tracked: TrackedCall,
) -> Result<ProposalDraft, DraftError> {
    let response = result.map_err(|error| DraftError::Gateway {
        error,
        tracked: tracked.clone(),
    })?;
    // The configured model, as the gateway tracked it: the append-only audit row never takes
    // the provider-reported name.
    let configured_model = tracked
        .model
        .clone()
        .unwrap_or_else(|| response.model.clone());
    let proposal = finalize(response.value, content).map_err(|_| DraftError::InvalidProposal {
        tracked: tracked.clone(),
    })?;
    let compliance = JobGuardrail::check(&proposal);
    Ok(ProposalDraft {
        content: proposal,
        compliance,
        generation: Generation {
            provider: response.provider,
            model: response.model,
            configured_model,
            prompt_version: PROMPT_VERSION,
            usage_record_id: response.usage_record_id,
        },
    })
}

/// Registers the committed per-language fixtures on a fake provider, selected by the
/// `Output language:` line of the instructions (ADR 0005 §5). Only an API that installs the
/// fake provider (`LLM_PROVIDER=fake`) calls this; a real provider never answers from a
/// fixture.
pub fn register_fixtures(fake: &FakeProvider) {
    for language in JobLanguage::ALL {
        fake.respond_for_marker(
            PURPOSE,
            &format!("Output language: {}", language.as_str()),
            fixtures::proposal(*language),
        );
    }
}

#[cfg(test)]
mod tests;
