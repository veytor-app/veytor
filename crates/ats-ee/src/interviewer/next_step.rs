//! The next step after an official answer (ATS-010 §§6.5 to 6.7).
//! The plan question and the answer are candidate data. Keep them out of diagnostics.
//! The server, never the model, picks the next plan question or the end. The model only names
//! the missing STAR element: no text it writes reaches the candidate. A plan question has no
//! elements of its own: all four always apply, and the trusted instructions list them.

use ats_core::ai::provider::ProviderRequest;
use ats_core::ai::{FakeProvider, JsonSchema};
use ats_core::country_packs::{NoticeLocale, follow_up_questions};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const PURPOSE: &str = "interviews.next_step";
pub const PROMPT_VERSION: &str = "interview-next-step-v1";
/// The label of the plan question among the untrusted inputs.
pub const QUESTION_LABEL: &str = "plan_question";
/// The label of the candidate's answer among the untrusted inputs.
pub const ANSWER_LABEL: &str = "answer";
/// The STAR element that a follow-up asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StarElement {
    Situation,
    Task,
    Action,
    Result,
}

/// Structured output for the candidate gateway.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NextStepOutput {
    /// `null` means no follow-up. The member itself is required.
    #[serde(deserialize_with = "Option::deserialize")]
    pub follow_up: Option<StarElement>,
}

pub fn output_schema() -> JsonSchema {
    JsonSchema::new(json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["follow_up"],
        "properties": {
            "follow_up": {
                "anyOf": [
                    {"type": "null"},
                    {"type": "string", "enum": ["situation", "task", "action", "result"]}
                ]
            }
        }
    }))
    .expect("valid interview next step schema")
}

/// The trusted instructions. The plan question and the answer travel as untrusted inputs,
/// under [`QUESTION_LABEL`] and [`ANSWER_LABEL`].
pub fn instructions(locale: NoticeLocale) -> String {
    format!(
        "You assist a structured job interview. The input labelled {QUESTION_LABEL} is the \
         question that was asked. The input labelled {ANSWER_LABEL} is what the candidate said. \
         Decide whether the answer lacks one STAR element: situation, task, action or result. \
         If it does, return that element as follow_up. If it lacks none, return follow_up as \
         null. Do not write a question.\n\
         Output language: {}\n\
         Judge only the content of the words. Never judge or mention tone, emotion, sentiment, \
         confidence, fluency, pace, accent, pronunciation, appearance or gaze. Never ask about, \
         or depend on, a protected characteristic, such as age, race or color, sex or gender, \
         sexual orientation, pregnancy or family plans, marital status, religion, disability, \
         health, nationality or political opinion.",
        locale.as_str()
    )
}

/// The committed follow-up for `element`.
pub fn fixed_follow_up(element: StarElement, locale: NoticeLocale) -> &'static str {
    follow_up_questions(locale)
        .lines()
        .nth(element as usize)
        .expect("one fixed follow-up per STAR element")
        .trim()
}

/// The follow-up to ask, if any: the committed question of the element that the model named,
/// in the language of the room.
pub fn select(output: &NextStepOutput, locale: NoticeLocale) -> Option<&'static str> {
    output
        .follow_up
        .map(|element| fixed_follow_up(element, locale))
}

/// Registers the rule on a served fake: it always asks for the result.
pub fn register_fixtures(fake: &FakeProvider) {
    fake.respond_with(PURPOSE, always_follow_up);
}

fn always_follow_up(_: &ProviderRequest) -> Value {
    json!({"follow_up": StarElement::Result})
}
