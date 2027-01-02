//! Official attempt question plans (ATS-010 §§5.3 and 6.6).
//! Question text and skill names can contain candidate data. Keep them out of diagnostics.

use ats_core::ai::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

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
    pub text: String,
    pub criterion_id: Uuid,
    pub anchor: Anchor,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Anchor {
    Position { index: u32 },
    Skill { name: String },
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
    // At least one visible character and no control character: PostgreSQL refuses a NUL in
    // `jsonb`.
    let text = |max: usize| json!({"type": "string", "maxLength": max, "pattern": "^\\P{Cc}*[^\\p{Z}\\p{Cc}]\\P{Cc}*$"});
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
