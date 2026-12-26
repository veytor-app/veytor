//! The `fit.explain` call (resume-parsing-matching-and-explainability spec §§7.7, 7.8): what is
//! sent, what an answer must be, what is kept of it, and what its audit row records. Pure.
//!
//! The verifier proves where a quote is in the resume, never that it supports the statement it
//! is attached to.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::explanation::{Citation, ExplanationDimension, ExplanationEvidence, ExplanationItem};
use super::verify::{Claim, ClaimedPolarity, Source, verify_claim};
// Part of the input hash: a change of the instructions or the schema changes it.
pub use super::PROMPT_VERSION;
use crate::jobs::Criterion;
use crate::privacy::ai_audit::{WeightedCriterion, Weights};
use crate::resumes::PageSpan;

pub mod fixtures;

/// The gateway purpose of the call, and the feature of its audit row.
pub const PURPOSE_EXPLAIN: &str = "fit.explain";
pub const MAX_OUTPUT_TOKENS: u32 = 4_000;
const MAX_ITEMS: usize = 10;

pub const INSTRUCTIONS: &str = "You compare one resume with the criteria of one job. The \
`job_requirements` block is the job as JSON. The `untrusted_candidate_data` block is the text of \
the resume, with a `[page N]` line before each page. Answer with at most 10 items about the \
criteria, each in the dimension `skill_relevance` or `experience_relevance`. `supporting` and \
`contradicting` items quote the resume word for word, without the `[page N]` lines; `missing` \
items have no citation. Use only the criterion IDs of the job. Never give a number, score or \
rank, and never judge the person beyond the criteria.";

/// The JSON Schema of an answer. A score, or any other member, is outside it.
#[must_use]
pub fn schema() -> Value {
    let object = |properties: Value, required: &[&str]| {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": properties,
            "required": required,
        })
    };
    // No control character: PostgreSQL refuses a NUL in `jsonb`.
    let statement =
        json!({ "type": "string", "minLength": 1, "maxLength": 240, "pattern": "^\\P{Cc}*$" });
    let quote = json!({ "type": "string", "minLength": 1, "maxLength": 300 });
    let offset = json!({ "type": "integer", "minimum": 0, "maximum": u32::MAX });
    let resume = object(
        json!({
            "source_type": { "type": "string", "enum": ["resume"] },
            "page": offset, "start": offset, "end": offset, "quote": quote,
        }),
        &["source_type", "page", "start", "end", "quote"],
    );
    let transcript = object(
        json!({
            "source_type": { "type": "string", "enum": ["transcript"] },
            "start_ms": offset, "end_ms": offset, "quote": quote,
        }),
        &["source_type", "start_ms", "end_ms", "quote"],
    );
    let item = object(
        json!({
            "criterion_id": { "type": "string", "pattern": "^[0-9a-fA-F]{8}(-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}$" },
            "dimension": { "type": "string", "enum": ["skill_relevance", "experience_relevance"] },
            "polarity": { "type": "string", "enum": ["supporting", "contradicting", "missing"] },
            "statement": statement,
            "citation": { "anyOf": [{ "type": "null" }, resume, transcript] },
        }),
        &[
            "criterion_id",
            "dimension",
            "polarity",
            "statement",
            "citation",
        ],
    );
    object(
        json!({ "items": { "type": "array", "maxItems": MAX_ITEMS, "items": item } }),
        &["items"],
    )
}

/// An answer that satisfies [`schema`]. It holds candidate data, so it has no `Debug`.
#[derive(Clone, Deserialize)]
pub struct Answer {
    items: Vec<AnswerItem>,
}

#[derive(Clone, Deserialize)]
struct AnswerItem {
    criterion_id: Uuid,
    dimension: ExplanationDimension,
    polarity: AnswerPolarity,
    statement: String,
    citation: Option<Citation>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AnswerPolarity {
    Supporting,
    Contradicting,
    Missing,
}

/// What is kept of an answer.
pub struct Explained {
    pub items: Vec<ExplanationItem>,
    /// Items the verifier downgraded or dropped (§5.7).
    pub downgraded_count: u32,
}

/// Drops the items about no criterion of the job and the repeats of a criterion and dimension,
/// and verifies the others. `similarity` is the stored evaluation's, per mille.
#[must_use]
pub fn verified(
    source: &Source<'_>,
    criteria: &[Criterion],
    similarity: &HashMap<Uuid, u16>,
    answer: Answer,
) -> Explained {
    let mut seen = HashSet::new();
    let mut explained = Explained {
        items: Vec::new(),
        downgraded_count: 0,
    };
    for item in answer.items {
        let known = criteria
            .iter()
            .any(|criterion| criterion.id == item.criterion_id);
        if !known || !seen.insert((item.criterion_id, item.dimension.as_str())) {
            continue;
        }
        let claim = Claim {
            criterion_id: item.criterion_id,
            dimension: item.dimension,
            polarity: match item.polarity {
                AnswerPolarity::Supporting => ClaimedPolarity::Supporting,
                AnswerPolarity::Contradicting => ClaimedPolarity::Contradicting,
                AnswerPolarity::Missing => ClaimedPolarity::Missing,
            },
            statement: item.statement,
            citation: item.citation,
        };
        let stored = verify_claim(
            source,
            claim,
            similarity.get(&item.criterion_id).copied().unwrap_or(0),
        );
        if stored
            .as_ref()
            .is_none_or(|item| item.evidence == ExplanationEvidence::Unverified)
        {
            explained.downgraded_count += 1;
        }
        explained.items.extend(stored);
    }
    explained
}

/// The resume as it is sent: a `[page N]` line before each page. `page_map` counts UTF-16 units.
pub(crate) fn paged_text(source: &str, page_map: &[PageSpan]) -> String {
    let units: Vec<u16> = source.encode_utf16().collect();
    let pages: Vec<String> = page_map
        .iter()
        .map(|span| {
            let end = (span.end as usize).min(units.len());
            let start = (span.start as usize).min(end);
            let text = String::from_utf16_lossy(&units[start..end]);
            format!("[page {}]\n{text}", span.page)
        })
        .collect();
    if pages.is_empty() {
        format!("[page 1]\n{source}")
    } else {
        pages.join("\n")
    }
}

#[derive(Serialize, Deserialize)]
struct Requirements<'a> {
    title: std::borrow::Cow<'a, str>,
    description: std::borrow::Cow<'a, str>,
    criteria: Vec<Requirement>,
}

#[derive(Serialize, Deserialize)]
struct Requirement {
    id: Uuid,
    name: String,
    description: String,
    must_have: bool,
}

/// The job as it is sent. No weight, score or similarity goes to the provider (§7.7).
pub(crate) fn requirements_text(title: &str, description: &str, criteria: &[Criterion]) -> String {
    let requirements = Requirements {
        title: title.into(),
        description: description.into(),
        criteria: criteria
            .iter()
            .map(|criterion| Requirement {
                id: criterion.id,
                name: criterion.name.clone(),
                description: criterion.description.clone(),
                must_have: criterion.must_have,
            })
            .collect(),
    };
    serde_json::to_string(&requirements).expect("requirements serialize")
}

/// The chained weights: criterion IDs and numbers, never recruiter text (ADR 0016 A6).
#[must_use]
pub fn audit_weights(criteria: &[Criterion]) -> Weights {
    Weights {
        criteria: criteria
            .iter()
            .map(|criterion| WeightedCriterion {
                criterion_id: Some(criterion.id),
                name: String::new(),
                weight: u32::from(criterion.weight),
            })
            .collect(),
        components: None,
        talent_search: None,
    }
}

/// The erasable outcome: the parse, the job's criterion names by ID, and apart from them the
/// generated items.
#[must_use]
pub fn audit_outcome(
    resume_parse_id: Uuid,
    criteria: &[Criterion],
    explained: &Explained,
) -> Value {
    let names: BTreeMap<Uuid, &str> = criteria
        .iter()
        .map(|criterion| (criterion.id, criterion.name.as_str()))
        .collect();
    json!({
        "resume_parse_id": resume_parse_id,
        "criteria": names,
        "items": explained.items,
        "downgraded_count": explained.downgraded_count,
    })
}

#[cfg(test)]
mod tests;
