//! Official attempt question plans (ATS-010 §§5.3 and 6.6).
//! Question text and skill names can contain candidate data. Keep them out of diagnostics.

use ats_core::ai::provider::ProviderRequest;
use ats_core::ai::{FakeProvider, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::visible_text;

pub const PURPOSE: &str = "interviews.question_plan";
/// The longest question a candidate is asked, in characters.
pub const MAX_QUESTION_CHARS: usize = ats_core::jobs::MAX_QUESTION_CHARS;
/// The longest skill name the parsed profile holds, in characters.
pub const MAX_SKILL_NAME_CHARS: usize = 120;
/// The highest `question_count` an interview allows.
pub const MAX_QUESTIONS: usize = 8;

/// Structured output for the candidate gateway. The planner checks the proposed
/// criteria and anchors against the job and the permitted profile before storage.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionPlanOutput {
    pub questions: Vec<QuestionProposal>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionProposal {
    #[serde(deserialize_with = "visible_text")]
    pub text: String,
    pub criterion_id: Uuid,
    pub anchor: Anchor,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Anchor {
    Position {
        index: u32,
    },
    Skill {
        #[serde(deserialize_with = "visible_text")]
        name: String,
    },
    Criterion {},
}

/// The ordered JSON array stored on an official attempt.
pub type QuestionPlan = Vec<PlannedQuestion>;

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PlannedQuestion {
    pub question_id: Uuid,
    pub text: String,
    /// General STAR questions for jobs without criteria have no criterion.
    pub criterion_id: Option<Uuid>,
    pub anchor: Anchor,
}

impl PlannedQuestion {
    /// Issue an ID after the planner has selected the final question.
    pub fn new(text: String, criterion_id: Option<Uuid>, anchor: Anchor) -> Self {
        Self {
            question_id: Uuid::new_v4(),
            text,
            criterion_id,
            anchor,
        }
    }
}

/// The provider may propose a short plan. The planner fills gaps after validation.
pub fn output_schema() -> JsonSchema {
    // The content rules are checked when the answer is decoded (`visible_text`).
    let text = |max: usize| json!({"type": "string", "minLength": 1, "maxLength": max});
    JsonSchema::new(json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["questions"],
        "properties": {
            "questions": {
                "type": "array",
                "maxItems": MAX_QUESTIONS,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["text", "criterion_id", "anchor"],
                    "properties": {
                        "text": text(MAX_QUESTION_CHARS),
                        "criterion_id": {
                            "type": "string",
                            "pattern": "^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$"
                        },
                        "anchor": {
                            "anyOf": [
                                {
                                    "type": "object",
                                    "additionalProperties": false,
                                    "required": ["kind", "index"],
                                    "properties": {
                                        "kind": {"type": "string", "enum": ["position"]},
                                        "index": {"type": "integer", "minimum": 0, "maximum": u32::MAX}
                                    }
                                },
                                {
                                    "type": "object",
                                    "additionalProperties": false,
                                    "required": ["kind", "name"],
                                    "properties": {
                                        "kind": {"type": "string", "enum": ["skill"]},
                                        "name": text(MAX_SKILL_NAME_CHARS)
                                    }
                                },
                                {
                                    "type": "object",
                                    "additionalProperties": false,
                                    "required": ["kind"],
                                    "properties": {
                                        "kind": {"type": "string", "enum": ["criterion"]}
                                    }
                                }
                            ]
                        }
                    }
                }
            }
        }
    }))
    .expect("valid interview question plan schema")
}

/// Registers the rule on a served fake: one question for each planned slot, cycling through
/// the job's criteria, each anchored to its criterion.
pub fn register_fixtures(fake: &FakeProvider) {
    fake.respond_with(PURPOSE, criterion_questions);
}

fn criterion_questions(request: &ProviderRequest) -> Value {
    // The instructions open with the number of questions that the room asked for.
    let count = request
        .instructions
        .split_whitespace()
        .nth(1)
        .and_then(|word| word.parse::<usize>().ok())
        .unwrap_or_default();
    let criteria: String = request
        .content
        .lines()
        .skip_while(|line| !line.ends_with("label=\"criteria\">"))
        .skip(1)
        .take_while(|line| !line.starts_with("</untrusted-"))
        .collect();
    let criteria: Vec<Value> = serde_json::from_str(&criteria).unwrap_or_default();
    let questions: Vec<Value> = criteria
        .iter()
        .cycle()
        .take(count)
        .zip(1..)
        .map(|(criterion, number)| {
            json!({
                "text": format!("Tell me about a past situation that shows this skill, example {number}."),
                "criterion_id": criterion["id"],
                "anchor": {"kind": "criterion"},
            })
        })
        .collect();
    json!({ "questions": questions })
}
