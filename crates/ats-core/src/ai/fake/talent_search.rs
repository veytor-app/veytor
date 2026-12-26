//! The fake provider's `talent_search.parse` rule (ADR 0012 section 7). Installed only with the
//! fake adapter; a real adapter never sees it.
//!
//! `talent_search/fixtures.tsv` holds one committed answer per query:
//! `query_sha256 <TAB> locale <TAB> used_by <TAB> json`. The hash is of the query as the provider
//! sees it (canonical, number runs replaced by placeholders), lowercased, with its whitespace
//! collapsed. A `# query:` line above a row states the query it was made from, and `used_by`
//! names the journey that types it. A query that is not in the file is answered with itself as
//! the semantic text. An end-to-end journey types a query through `searchInPlainWords`; a query
//! it leaves unmapped on purpose is listed on a `# unmapped:` line.

use std::collections::HashMap;
use std::sync::LazyLock;

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::ai::FakeProvider;
use crate::ai::provider::ProviderRequest;
use crate::talent::natural::{PURPOSE, QUERY_LABEL};

/// The committed answers.
pub const FIXTURES: &str = include_str!("talent_search/fixtures.tsv");

static ANSWERS: LazyLock<HashMap<&'static str, Value>> = LazyLock::new(|| {
    FIXTURES
        .lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .filter_map(|line| {
            let mut columns = line.split('\t');
            let hash = columns.next()?;
            let answer = columns.nth(2)?;
            Some((hash, serde_json::from_str(answer).ok()?))
        })
        .collect()
});

/// Registers the rule on a served fake.
pub fn register_fixtures(fake: &FakeProvider) {
    fake.respond_with(PURPOSE, parse);
}

/// The key of a fixture: the SHA-256 of the query as the provider sees it, normalized.
pub fn fixture_key(query: &str) -> String {
    let normalized = query
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    hex::encode(Sha256::digest(normalized.as_bytes()))
}

/// The untrusted input labelled `recruiter_query`, never the instructions.
fn recruiter_query(content: &str) -> Option<&str> {
    let opening = format!(" label=\"{QUERY_LABEL}\">\n");
    let (_, after) = content.split_once(&opening)?;
    after
        .rsplit_once(&format!("\n{}", crate::ai::sanitize::CLOSING_PREFIX))
        .map(|(query, _)| query)
}

fn parse(request: &ProviderRequest) -> Value {
    let query = recruiter_query(&request.content).unwrap_or_default();
    ANSWERS
        .get(fixture_key(query).as_str())
        .cloned()
        .unwrap_or_else(|| {
            let semantic: String = query.chars().take(500).collect();
            json!({ "semantic_text": semantic, "filter": {}, "unparsed": [] })
        })
}
