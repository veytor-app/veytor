//! Enterprise AI interviewer contracts (ADR 0026 A5).

pub mod next_step;
pub mod question_plan;

use ats_core::ai::gateway::CONTROL_CHARACTER;
use serde::{Deserialize, Deserializer, de::Error};

/// Decodes a model-written text a person reads: not blank, and with no control character
/// (PostgreSQL refuses a NUL in `jsonb`). The schema does not say this with a `pattern`, which
/// some provider grammar backends refuse or misread. Neither error holds the text.
pub(crate) fn visible_text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let text = String::deserialize(deserializer)?;
    if text.chars().any(char::is_control) {
        return Err(D::Error::custom(CONTROL_CHARACTER));
    }
    if text.trim().is_empty() {
        return Err(D::Error::custom("a blank text"));
    }
    Ok(text)
}
