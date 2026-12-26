//! The fake provider's committed translations (ADR 0012 section 7): each one is valid, is keyed
//! on the query as the provider sees it, and covers what the journeys type.

use std::collections::HashMap;
use std::path::Path;

use ats_core::ai::fake::talent_search::{FIXTURES, fixture_key};
use ats_core::country_packs::CountryCode;
use ats_core::talent::canonical_text;
use ats_core::talent::natural::{HeldQuery, resolve, schema};

/// The query of each `# query:` line, and the answer of the row below it.
fn rows() -> Vec<(String, String, serde_json::Value)> {
    let mut lines = FIXTURES.lines().skip(1);
    let mut rows = Vec::new();
    while let Some(line) = lines.next() {
        if line.starts_with("# unmapped: ") {
            continue;
        }
        let query = line.strip_prefix("# query: ").expect("a query line");
        let row: Vec<&str> = lines.next().expect("a row").split('\t').collect();
        let [hash, locale, used_by, answer] = row[..] else {
            panic!("four columns: {query}");
        };
        assert!(["en-US", "pt-BR"].contains(&locale), "{query}");
        assert!(used_by.ends_with(".spec.ts"), "{query}");
        rows.push((
            query.to_owned(),
            hash.to_owned(),
            serde_json::from_str(answer).expect("JSON"),
        ));
    }
    rows
}

fn key_of(query: &str) -> String {
    fixture_key(HeldQuery::new(canonical_text(query)).text())
}

#[test]
fn every_fixture_is_keyed_valid_and_needs_no_repair() {
    let brazil = CountryCode::parse("BR").expect("a country");
    let rows = rows();
    assert!(!rows.is_empty());
    for (query, hash, answer) in rows {
        assert_eq!(hash, key_of(&query), "{query}");
        assert!(schema().is_valid(&answer), "{query}");
        let answer = serde_json::from_value(answer).expect("a translation");
        let held = HeldQuery::new(canonical_text(&query));
        let found = resolve(&held, answer, brazil, |_, _| true);
        assert!(found.notes.is_empty(), "{query}: {:?}", found.notes);
    }
}

/// A journey types a query with `searchInPlainWords(page, "…")`.
#[test]
fn every_query_a_journey_types_has_a_fixture_or_is_named_unmapped() {
    let mapped: HashMap<String, ()> = rows().into_iter().map(|(_, hash, _)| (hash, ())).collect();
    let unmapped: Vec<String> = FIXTURES
        .lines()
        .filter_map(|line| line.strip_prefix("# unmapped: "))
        .map(key_of)
        .collect();
    let journeys = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../frontend/e2e");
    for entry in std::fs::read_dir(journeys).expect("the journeys") {
        let path = entry.expect("an entry").path();
        if !path.to_string_lossy().ends_with(".spec.ts") {
            continue;
        }
        let source = std::fs::read_to_string(&path).expect("a journey");
        for call in source.split("searchInPlainWords(page,").skip(1) {
            let literal = call.trim_start();
            let quote = literal.chars().next().expect("an argument");
            assert!(
                matches!(quote, '"' | '\''),
                "{}: type the query as a string literal",
                path.display()
            );
            let query = literal[1..].split(quote).next().expect("a literal");
            let key = key_of(query);
            assert!(
                mapped.contains_key(&key) || unmapped.contains(&key),
                "{}: no fixture for {query:?}",
                path.display()
            );
        }
    }
}
