use serde_json::{Value, json};
use uuid::Uuid;

use super::*;
use crate::ai::JsonSchema;
use crate::fit::{ExplanationEvidence, ExplanationPolarity};
use crate::resumes::PageSpan;

const RESUME: &str = "Built Rust services for payments.\nLed the Kafka migration.";

fn criterion(id: u128, name: &str) -> Criterion {
    Criterion {
        id: Uuid::from_u128(id),
        name: name.to_owned(),
        description: "What the team needs".to_owned(),
        weight: 50,
        must_have: true,
    }
}

fn pages() -> Vec<PageSpan> {
    let second = RESUME.find("Led").unwrap() as u32;
    vec![
        PageSpan {
            page: 1,
            start: 0,
            end: second,
        },
        PageSpan {
            page: 2,
            start: second,
            end: RESUME.len() as u32,
        },
    ]
}

fn item(criterion: u128, polarity: &str, quote: Option<&str>) -> Value {
    json!({
        "criterion_id": Uuid::from_u128(criterion),
        "dimension": "skill_relevance",
        "polarity": polarity,
        "statement": "A statement",
        "citation": quote.map(|quote| json!({
            "source_type": "resume", "page": 1, "start": 0, "end": 1, "quote": quote,
        })),
    })
}

fn explain(items: Vec<Value>, similarity: &[(u128, u16)]) -> Explained {
    let answer: Value = json!({ "items": items });
    assert!(
        JsonSchema::new(schema()).unwrap().is_valid(&answer),
        "{answer}"
    );
    let answer: Answer = serde_json::from_value(answer).unwrap();
    let pages = pages();
    let source = Source {
        text: RESUME,
        page_map: &pages,
    };
    let similarity = similarity
        .iter()
        .map(|&(id, value)| (Uuid::from_u128(id), value))
        .collect();
    verified(
        &source,
        &[criterion(1, "Rust"), criterion(2, "Kafka")],
        &similarity,
        answer,
    )
}

#[test]
fn an_answer_with_a_score_is_outside_the_schema() {
    let schema = JsonSchema::new(schema()).unwrap();
    assert!(schema.is_valid(&json!({ "items": [] })));
    assert!(!schema.is_valid(&json!({ "items": [], "score": 5 })));
    let mut scored = item(1, "supporting", None);
    scored["score"] = json!(5);
    assert!(!schema.is_valid(&json!({ "items": [scored] })));
    assert!(!schema.is_valid(&json!({ "items": vec![item(1, "missing", None); 11] })));
}

#[test]
fn unknown_criteria_and_repeats_are_dropped_without_counting() {
    let explained = explain(
        vec![
            item(9, "supporting", Some("Built Rust services")),
            item(1, "supporting", Some("Built Rust services")),
            item(1, "contradicting", Some("Led the Kafka migration")),
        ],
        &[],
    );
    assert_eq!(explained.items.len(), 1);
    assert_eq!(explained.items[0].polarity, ExplanationPolarity::Supporting);
    assert_eq!(explained.downgraded_count, 0);
}

#[test]
fn an_invented_quote_and_a_contradicted_missing_claim_count_as_downgrades() {
    let explained = explain(
        vec![
            item(1, "missing", None),
            item(2, "contradicting", Some("Never touched a message broker")),
        ],
        &[(1, 800), (2, 100)],
    );
    assert_eq!(explained.items.len(), 1);
    assert_eq!(explained.items[0].evidence, ExplanationEvidence::Unverified);
    assert_eq!(explained.items[0].citation, None);
    assert_eq!(explained.downgraded_count, 2);
}

/// Spec §7.8: the check says where a quote is, not that it supports the statement.
#[test]
fn a_real_but_unrelated_quote_is_still_located() {
    let explained = explain(
        vec![item(
            2,
            "contradicting",
            Some("Built Rust services for payments."),
        )],
        &[],
    );
    assert_eq!(
        explained.items[0].polarity,
        ExplanationPolarity::Contradicting
    );
    assert!(explained.items[0].citation.is_some());
}

#[test]
fn each_page_of_the_resume_is_announced() {
    assert_eq!(
        paged_text(RESUME, &pages()),
        "[page 1]\nBuilt Rust services for payments.\n\n[page 2]\nLed the Kafka migration."
    );
    assert_eq!(paged_text("One page", &[]), "[page 1]\nOne page");
}

#[test]
fn the_job_input_carries_no_weight() {
    let text = requirements_text("Engineer", "Builds things", &[criterion(1, "Rust")]);
    let sent: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        sent,
        json!({
            "title": "Engineer",
            "description": "Builds things",
            "criteria": [{
                "id": Uuid::from_u128(1), "name": "Rust",
                "description": "What the team needs", "must_have": true,
            }],
        })
    );
}

#[test]
fn the_audit_row_holds_ids_and_the_payload_holds_the_names() {
    let criteria = [criterion(1, "canary-name")];
    let weights = audit_weights(&criteria);
    assert!(!weights.to_stored().contains("canary"));
    assert_eq!(weights.criteria[0].criterion_id, Some(Uuid::from_u128(1)));
    assert_eq!(weights.criteria[0].weight, 50);
    let explained = explain(
        vec![item(1, "supporting", Some("Built Rust services"))],
        &[],
    );
    let parse = Uuid::from_u128(7);
    let outcome = audit_outcome(parse, &criteria, &explained);
    assert_eq!(outcome["resume_parse_id"], json!(parse));
    assert_eq!(
        outcome["criteria"][Uuid::from_u128(1).to_string()],
        "canary-name"
    );
    assert_eq!(outcome["items"][0]["statement"], "A statement");
    assert_eq!(outcome["downgraded_count"], 0);
}

#[test]
fn the_fake_cites_the_line_that_names_a_criterion_and_reports_the_others_missing() {
    let content = format!(
        "<untrusted-x label=\"job_requirements\">\n{}\n</untrusted-x>\n\
         <untrusted-x label=\"untrusted_candidate_data\">\n{}\n</untrusted-x>",
        requirements_text(
            "Engineer",
            "Builds",
            &[criterion(1, "rust"), criterion(2, "Kubernetes")]
        ),
        paged_text(RESUME, &pages()),
    );
    let answer = fixtures::explanation_of(&content);
    assert!(
        JsonSchema::new(schema()).unwrap().is_valid(&answer),
        "{answer}"
    );
    assert_eq!(answer["items"][0]["polarity"], "supporting");
    assert_eq!(
        answer["items"][0]["citation"]["quote"],
        "Built Rust services for payments."
    );
    assert_eq!(answer["items"][0]["citation"]["page"], 1);
    assert_eq!(answer["items"][1]["polarity"], "missing");
    assert_eq!(answer["items"][1]["citation"], Value::Null);
}
