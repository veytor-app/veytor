//! The fake provider's `resume.extract` rule (ADR 0016 A9). Installed only with the fake adapter
//! under `LLM_PROVIDER=fake`; a real adapter never sees it.
//!
//! A fixture resume is plain text, in a PDF or DOCX, with one fact per line. The first marker line
//! is required; other lines are ignored. Members are separated by `|`, months are `YYYY-MM`, and
//! a window with no end month is current.
//!
//! ```text
//! VEYTOR-RESUME-FIXTURE 1
//! Location: BR | 50000-000 | Recife
//! Position: Backend Engineer | Example Ltda | 2020-01 | 2022-06
//! Skill: Rust | 2020-01..2022-06, 2023-01..
//! Language: English | C1
//! ```
//!
//! A text without the marker gets `null`, which no schema accepts, so it fails the same way every
//! time.

use serde_json::{Value, json};

use crate::ai::FakeProvider;
use crate::ai::provider::ProviderRequest;

use super::PURPOSE_EXTRACT;

const MARKER: &str = "VEYTOR-RESUME-FIXTURE 1";

/// Registers the rule on a served fake.
pub fn register_fixtures(fake: &FakeProvider) {
    fake.respond_with(PURPOSE_EXTRACT, extract);
}

fn extract(request: &ProviderRequest) -> Value {
    profile_of(&request.content)
}

fn profile_of(text: &str) -> Value {
    let mut lines = text.lines().map(str::trim);
    if !lines.any(|line| line == MARKER) {
        return Value::Null;
    }
    let mut location = json!({});
    let (mut positions, mut skills, mut languages) = (Vec::new(), Vec::new(), Vec::new());
    for line in lines {
        let Some((kind, rest)) = line.split_once(':') else {
            continue;
        };
        let parts: Vec<&str> = rest.split('|').map(str::trim).collect();
        match kind {
            "Location" => {
                location = json!({
                    "country_code": member(&parts, 0),
                    "postal_code": member(&parts, 1),
                    "city": member(&parts, 2),
                });
            }
            "Position" => positions.push(json!({
                "title": member(&parts, 0),
                "employer": member(&parts, 1),
                "start": member(&parts, 2),
                "end": member(&parts, 3),
            })),
            "Skill" => {
                let windows: Vec<Value> = member(&parts, 1)
                    .into_iter()
                    .flat_map(|windows| windows.split(','))
                    .filter_map(|window| window.trim().split_once(".."))
                    .map(|(start, end)| {
                        json!({ "start": start, "end": (!end.is_empty()).then_some(end) })
                    })
                    .collect();
                skills.push(json!({ "name": member(&parts, 0), "windows": windows }));
            }
            "Language" => {
                languages.push(json!({ "language": member(&parts, 0), "level": member(&parts, 1) }))
            }
            _ => {}
        }
    }
    json!({
        "version": 1,
        "location": location,
        "positions": positions,
        "skills": skills,
        "languages": languages,
    })
}

/// A member that is empty is absent.
fn member<'a>(parts: &[&'a str], index: usize) -> Option<&'a str> {
    parts.get(index).copied().filter(|part| !part.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resumes::{ParsedProfile, profile};

    #[test]
    fn a_fixture_resume_gives_a_profile_the_schema_accepts() {
        let answer = profile_of(
            "<untrusted-x label=\"untrusted_candidate_data\">\nVEYTOR-RESUME-FIXTURE 1\n\
             Location: BR | | Recife\nPosition: Backend Engineer | Example | 2020-01 | 2022-06\n\
             Position: Lead | | 2022-07\nSkill: Rust | 2020-01..2022-06, 2023-01..\n\
             Language: English | C1\n</untrusted-x>",
        );
        let schema = jsonschema::JSONSchema::compile(&profile::schema()).expect("schema");
        assert!(schema.is_valid(&answer), "{answer}");
        let parsed: ParsedProfile = serde_json::from_value(answer).expect("profile");
        assert_eq!(parsed.positions.len(), 2);
        assert_eq!(parsed.skills[0].windows.len(), 2);
        assert!(parsed.location.postal_code.is_none());
    }

    #[test]
    fn a_text_that_is_not_a_fixture_gets_an_answer_no_schema_accepts() {
        assert_eq!(profile_of("Ada Lovelace\nSkill: Rust"), Value::Null);
    }
}
