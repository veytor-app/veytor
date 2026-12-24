//! The server's rules for a parsed profile (resume-parsing-matching-and-explainability spec §6.4):
//! the schema a provider answer must satisfy, its normalization, and the derived values.

use std::fmt;

use serde_json::{Value, json};
use unicode_normalization::UnicodeNormalization;

use super::{ParsedProfile, ProfileSkill, SkillWindow};

/// The longest text member, in characters.
const MAX_TEXT: usize = 120;
const MAX_POSITIONS: usize = 30;
const MAX_SKILLS: usize = 100;
const MAX_LANGUAGES: usize = 10;

/// A calendar month, counted from year 0 so that arithmetic is plain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Month(u32);

impl Month {
    #[must_use]
    pub fn new(year: u16, month: u8) -> Option<Self> {
        (year <= 9999 && (1..=12).contains(&month))
            .then(|| Self(u32::from(year) * 12 + u32::from(month) - 1))
    }

    /// Reads `YYYY-MM`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (year, month) = text.split_once('-')?;
        let digits =
            |part: &str, len| part.len() == len && part.bytes().all(|b| b.is_ascii_digit());
        if !digits(year, 4) || !digits(month, 2) {
            return None;
        }
        Self::new(year.parse().ok()?, month.parse().ok()?)
    }

    /// The whole months from `earlier` to this month; 0 when `earlier` is not earlier.
    #[must_use]
    pub fn months_since(self, earlier: Self) -> u32 {
        self.0.saturating_sub(earlier.0)
    }
}

impl fmt::Display for Month {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}", self.0 / 12, self.0 % 12 + 1)
    }
}

/// The JSON Schema of an answer to `resume.extract`. A profile outside it is a schema violation,
/// so the gateway's repair attempt applies.
#[must_use]
pub fn schema() -> Value {
    // No control character: PostgreSQL refuses a NUL in `jsonb`, and no member needs the rest.
    let printable = "^\\P{Cc}*$";
    let text =
        json!({ "type": "string", "minLength": 1, "maxLength": MAX_TEXT, "pattern": printable });
    let optional_text = json!({ "type": ["string", "null"], "minLength": 1, "maxLength": MAX_TEXT, "pattern": printable });
    let pattern = "^[0-9]{4}-(0[1-9]|1[0-2])$";
    let month = json!({ "type": "string", "pattern": pattern });
    let optional_month = json!({ "type": ["string", "null"], "pattern": pattern });
    let object = |properties: Value, required: &[&str]| {
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": properties,
            "required": required,
        })
    };
    let list =
        |items: Value, max: usize| json!({ "type": "array", "maxItems": max, "items": items });
    let window = object(json!({ "start": month, "end": optional_month }), &["start"]);
    object(
        json!({
            "version": { "type": "integer", "enum": [1] },
            "location": object(
                json!({ "country_code": optional_text, "postal_code": optional_text, "city": optional_text }),
                &[],
            ),
            "positions": list(
                object(
                    json!({ "title": text, "employer": optional_text, "start": month, "end": optional_month }),
                    &["title", "start"],
                ),
                MAX_POSITIONS,
            ),
            "skills": list(
                object(json!({ "name": text, "windows": { "type": "array", "items": window } }), &["name"]),
                MAX_SKILLS,
            ),
            "languages": list(
                object(json!({ "language": text, "level": optional_text }), &["language"]),
                MAX_LANGUAGES,
            ),
        }),
        &["version", "positions", "skills", "languages"],
    )
}

/// The normalized form of a skill or other name (§6.6): NFKC, lowercase, whitespace collapsed and
/// trimmed.
#[must_use]
pub fn normalize_name(name: &str) -> String {
    let folded = name.nfkc().collect::<String>().to_lowercase();
    folded.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Applies the server's rules to a validated answer. `received` is the month the document was
/// received: nothing in it can be later.
#[must_use]
pub fn normalize(mut profile: ParsedProfile, received: Month) -> ParsedProfile {
    let named = |text: &str| !normalize_name(text).is_empty();
    let location = &mut profile.location;
    for member in [
        &mut location.country_code,
        &mut location.postal_code,
        &mut location.city,
    ] {
        member.take_if(|text| !named(text));
    }
    profile.positions.retain_mut(|position| {
        position.employer.take_if(|text| !named(text));
        let Some((start, end)) = clamp(&position.start, position.end.as_deref(), received) else {
            return false;
        };
        position.start = start.to_string();
        position.end = end.map(|end| end.to_string());
        named(&position.title)
    });
    let mut skills: Vec<(String, ProfileSkill)> = Vec::new();
    for skill in profile.skills {
        let key = normalize_name(&skill.name);
        if key.is_empty() {
            continue;
        }
        match skills.iter_mut().find(|(known, _)| *known == key) {
            Some((_, known)) => known.windows.extend(skill.windows),
            None => skills.push((key, skill)),
        }
    }
    profile.skills = skills
        .into_iter()
        .map(|(_, mut skill)| {
            skill.windows = merge(&skill.windows, received);
            skill
        })
        .collect();
    profile.languages.retain_mut(|language| {
        language.level.take_if(|text| !named(text));
        named(&language.language)
    });
    profile
}

/// The window with no month after `received`; `None` when it is not a window.
fn clamp(start: &str, end: Option<&str>, received: Month) -> Option<(Month, Option<Month>)> {
    let start = Month::parse(start)?.min(received);
    let end = match end {
        Some(end) => Some(Month::parse(end)?.min(received)),
        None => None,
    };
    (start <= end.unwrap_or(received)).then_some((start, end))
}

/// The windows sorted, with those that share a month merged. A window with no end is current.
fn merge(windows: &[SkillWindow], received: Month) -> Vec<SkillWindow> {
    let mut windows: Vec<(Month, Option<Month>)> = windows
        .iter()
        .filter_map(|window| clamp(&window.start, window.end.as_deref(), received))
        .collect();
    windows.sort_by_key(|&(start, end)| (start, end.unwrap_or(received)));
    let mut merged: Vec<(Month, Option<Month>)> = Vec::new();
    for (start, end) in windows {
        match merged.last_mut() {
            Some((_, last)) if start <= last.unwrap_or(received) => {
                // A current window stays current.
                *last = last.zip(end).map(|(a, b)| a.max(b));
            }
            _ => merged.push((start, end)),
        }
    }
    merged
        .into_iter()
        .map(|(start, end)| SkillWindow {
            start: start.to_string(),
            end: end.map(|end| end.to_string()),
        })
        .collect()
}

/// The months covered by the positions of a normalized profile, so overlapping jobs count once.
/// Both ends of a window count.
#[must_use]
pub fn experience_months(profile: &ParsedProfile, received: Month) -> u32 {
    let mut windows: Vec<(Month, Month)> = profile
        .positions
        .iter()
        .filter_map(|position| clamp(&position.start, position.end.as_deref(), received))
        .map(|(start, end)| (start, end.unwrap_or(received)))
        .collect();
    windows.sort_unstable();
    let mut counted_to = 0;
    let mut months = 0;
    for (start, end) in windows {
        let from = start.0.max(counted_to);
        months += (end.0 + 1).saturating_sub(from);
        counted_to = counted_to.max(end.0 + 1);
    }
    months
}

/// The month a skill of a normalized profile was last used.
#[must_use]
pub fn last_used(skill: &ProfileSkill, received: Month) -> Option<Month> {
    skill
        .windows
        .iter()
        .map(|window| {
            window
                .end
                .as_deref()
                .and_then(Month::parse)
                .unwrap_or(received)
        })
        .max()
}

#[cfg(test)]
mod tests;
