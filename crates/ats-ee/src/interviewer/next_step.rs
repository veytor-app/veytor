//! The next step after an official answer (ATS-010 §§6.5 to 6.7).
//! The plan question, the answer and the follow-up are candidate data. Keep them out of
//! diagnostics. The server, never the model, picks the next plan question or the end.

use std::fmt;

use ats_core::ai::provider::ProviderRequest;
use ats_core::ai::{FakeProvider, JsonSchema};
use ats_core::country_packs::{CountryCode, FieldKind, NoticeLocale, follow_up_questions};
use ats_core::jobs::{JobLanguage, guardrail::JobGuardrail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const PURPOSE: &str = "interviews.next_step";
pub const PROMPT_VERSION: &str = "interview-next-step-v1";
/// The label of the plan question among the untrusted inputs.
pub const QUESTION_LABEL: &str = "plan_question";
/// The label of the candidate's answer among the untrusted inputs.
pub const ANSWER_LABEL: &str = "answer";
/// The longest follow-up a candidate is asked, in characters.
pub const MAX_FOLLOW_UP_CHARS: usize = 300;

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
    pub follow_up: Option<FollowUp>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FollowUp {
    pub element: StarElement,
    pub text: String,
}

impl fmt::Debug for FollowUp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FollowUp")
            .field("element", &self.element)
            .finish_non_exhaustive()
    }
}

pub fn output_schema() -> JsonSchema {
    // At least one visible character and no control character: PostgreSQL refuses a NUL.
    let text = json!({
        "type": "string",
        "maxLength": MAX_FOLLOW_UP_CHARS,
        "pattern": "^\\P{Cc}*[^\\p{Z}\\p{Cc}\\p{Cf}]\\P{Cc}*$"
    });
    JsonSchema::new(json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["follow_up"],
        "properties": {
            "follow_up": {
                "anyOf": [
                    {"type": "null"},
                    {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["element", "text"],
                        "properties": {
                            "element": {
                                "type": "string",
                                "enum": ["situation", "task", "action", "result"]
                            },
                            "text": text
                        }
                    }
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
         If it does, return one follow_up that names that element and asks for it in one short \
         question of at most {MAX_FOLLOW_UP_CHARS} characters, on one line. If it lacks none, \
         return follow_up as null.\n\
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

/// The follow-up to ask, if any. It must pass the legal guardrail of `country`'s pack in the
/// language of the room, which may differ from the job's. A text that fails is replaced by the
/// fixed follow-up of the same element.
pub fn select(
    output: &NextStepOutput,
    country: CountryCode,
    locale: NoticeLocale,
) -> Option<String> {
    let follow_up = output.follow_up.as_ref()?;
    let text = follow_up.text.trim();
    let language = match locale {
        NoticeLocale::EnUs => JobLanguage::EnUs,
        NoticeLocale::PtBr => JobLanguage::PtBr,
    };
    let passes =
        JobGuardrail::check_text(text, country, FieldKind::KnockoutQuestion, language).is_empty();
    Some(if passes {
        text.to_owned()
    } else {
        fixed_follow_up(follow_up.element, locale).to_owned()
    })
}

/// Registers the rule on a served fake: it always asks for the result.
pub fn register_fixtures(fake: &FakeProvider) {
    fake.respond_with(PURPOSE, always_follow_up);
}

fn always_follow_up(request: &ProviderRequest) -> Value {
    // The gateway appends its own paragraph to the trusted instructions.
    let locale = if request
        .instructions
        .starts_with(&instructions(NoticeLocale::PtBr))
    {
        NoticeLocale::PtBr
    } else {
        NoticeLocale::EnUs
    };
    let element = StarElement::Result;
    json!({"follow_up": {"element": element, "text": fixed_follow_up(element, locale)}})
}
