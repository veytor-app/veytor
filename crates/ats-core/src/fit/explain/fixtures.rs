//! The fake provider's `fit.explain` rule (ADR 0016 A9). Installed only with the fake adapter
//! under `LLM_PROVIDER=fake`.
//!
//! For each of the first 10 criteria of the job: the first resume line that contains the
//! criterion's name, ignoring case, is cited as `supporting`; with no such line the criterion is
//! `missing`. The claimed span is always wrong, so a citation comes back `relocated`.

use serde_json::{Value, json};

use super::{MAX_ITEMS, PURPOSE_EXPLAIN, Requirements};
use crate::ai::FakeProvider;
use crate::ai::provider::ProviderRequest;

/// Registers the rule on a served fake.
pub fn register_fixtures(fake: &FakeProvider) {
    fake.respond_with(PURPOSE_EXPLAIN, explain);
}

fn explain(request: &ProviderRequest) -> Value {
    explanation_of(&request.content)
}

/// The lines of the untrusted block with this label.
fn block<'a>(content: &'a str, label: &str) -> impl Iterator<Item = &'a str> {
    let opening = format!("label=\"{label}\">");
    content
        .lines()
        .skip_while(move |line| !line.ends_with(&opening))
        .skip(1)
        .take_while(|line| !line.starts_with("</untrusted-"))
}

pub(super) fn explanation_of(content: &str) -> Value {
    let job: String = block(content, "job_requirements").collect();
    let Ok(job) = serde_json::from_str::<Requirements<'_>>(&job) else {
        return Value::Null;
    };
    let items: Vec<Value> = job
        .criteria
        .iter()
        .take(MAX_ITEMS)
        .map(|criterion| {
            let name = criterion.name.to_lowercase();
            let mut page = 1;
            let mut found = None;
            for line in block(content, "untrusted_candidate_data") {
                let number = line
                    .strip_prefix("[page ")
                    .and_then(|rest| rest.strip_suffix(']'))
                    .and_then(|number| number.parse::<u32>().ok());
                if let Some(number) = number {
                    page = number;
                } else if line.to_lowercase().contains(&name) {
                    let quote: String = line.trim().chars().take(300).collect();
                    found = Some(json!({
                        "source_type": "resume", "page": page, "start": 0, "end": 0,
                        "quote": quote,
                    }));
                    break;
                }
            }
            json!({
                "criterion_id": criterion.id,
                "dimension": "skill_relevance",
                "polarity": if found.is_some() { "supporting" } else { "missing" },
                "statement": if found.is_some() {
                    "The resume names this criterion."
                } else {
                    "The resume does not name this criterion."
                },
                "citation": found,
            })
        })
        .collect();
    json!({ "items": items })
}
