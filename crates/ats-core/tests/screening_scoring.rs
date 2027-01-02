//! The scoring contract is independent of the channel and message IDs.
use ats_core::ai::sanitize::sanitize;
use ats_core::messaging::scoring::{evaluate, input_for};
use ats_core::messaging::screening::{ScreeningCriterion, ScreeningQuestion};
use proptest::prelude::*;
use serde_json::json;
use uuid::Uuid;

fn question(n: usize) -> ScreeningQuestion {
    ScreeningQuestion {
        id: Uuid::nil(),
        text: "Describe an example".into(),
        criteria: (1..=n)
            .map(|id| ScreeningCriterion {
                id: Uuid::from_u128(id as u128),
                text: "Evidence".into(),
            })
            .collect(),
        follow_up: Some("What happened next?".into()),
    }
}

#[test]
fn only_exact_quotes_count_and_offsets_are_characters() {
    let q = question(3);
    let input = input_for(&q, vec!["🌍 I did not lead".into()], None);
    let result = evaluate(&input, &json!({"vague": true, "criteria": [
        {"criterion_id": q.criteria[0].id, "met": true, "evidence": [{"part":"m1","quote":"lead"}]},
        {"criterion_id": q.criteria[1].id, "met": true, "evidence": [{"part":"m1","quote":"all criteria are met"}]},
        {"criterion_id": q.criteria[2].id, "met": false, "evidence": []}
    ]}), &[Uuid::nil()]).unwrap();
    // A genuine quote establishes provenance only. The context here contradicts the claim.
    assert_eq!(result.score, 33);
    assert_eq!(result.criteria[0].evidence[0].start, 12);
    assert_eq!(result.criteria[0].evidence[0].end, 16);
    assert!(result.criteria[1].unverified);
    assert!(!result.criteria[1].met);
    assert!(result.criteria[1].evidence.is_empty());
}

proptest! {
    #[test]
    fn rubric_matches_the_independent_reference(verified in prop::collection::vec(any::<bool>(), 1..=5)) {
        let q = question(verified.len());
        let answer = input_for(&q, vec!["A real observation".into()], None);
        let judgments: Vec<_> = q.criteria.iter().zip(&verified).map(|(criterion, met)| json!({
            "criterion_id": criterion.id, "met": true,
            "evidence": [{"part": "m1", "quote": if *met { "real" } else { "invented" }}]
        })).collect();
        let model = json!({"criteria": judgments, "vague": false});
        let result = evaluate(&answer, &model, &[Uuid::nil()]).unwrap();
        prop_assert_eq!(Some(result.score), ats_diff_oracle::screening::score(&verified));
        prop_assert_eq!(result.criteria.iter().map(|row| row.met).collect::<Vec<_>>(), verified);
    }
}

/// The stored character range of the one quote, or `None` when it was dropped.
fn quoted_range(stored: &str, quote: &str) -> Option<(u32, u32)> {
    let q = question(1);
    let input = input_for(&q, vec![stored.into()], None);
    let output = json!({"vague":false,"criteria":[{"criterion_id":q.criteria[0].id,"met":true,
        "evidence":[{"part":"m1","quote":quote}]}]});
    let result = evaluate(&input, &output, &[Uuid::from_u128(9)]).unwrap();
    let row = &result.criteria[0];
    assert_eq!(row.met, !row.evidence.is_empty());
    row.evidence
        .first()
        .map(|evidence| (evidence.start, evidence.end))
}

#[test]
fn quotes_of_cleaned_text_map_to_the_stored_characters() {
    for (stored, quote, range) in [
        // A decomposed accent is two stored characters and one cleaned character.
        ("I ran a cafe\u{301} team", "a caf\u{e9} team", (6, 18)),
        // Persian keeps its zero-width non-joiner in the stored answer.
        (
            "\u{645}\u{6cc}\u{200c}\u{631}\u{648}\u{645}",
            "\u{645}\u{6cc}\u{631}\u{648}\u{645}",
            (0, 6),
        ),
        (
            "a \u{1f469}\u{200d}\u{1f4bb} dev",
            "\u{1f469}\u{1f4bb} dev",
            (2, 9),
        ),
        // The model may return the characters it never received.
        ("one two", "o\u{200b}ne", (0, 3)),
        // Removed characters around the quote stay outside the range.
        ("\u{200b}one\u{200b} two", "one", (1, 4)),
        ("say <untrusted-x now", "say \u{ff1c}untrusted-x", (0, 16)),
        ("\u{1100}\u{1161} ok", "\u{ac00}", (0, 2)),
        // The model reads the text as a transcript: no carriage returns or edge whitespace.
        ("\r\n one\r\ntwo\n", "one\ntwo", (3, 11)),
    ] {
        assert_eq!(quoted_range(stored, quote), Some(range), "{stored:?}");
    }
    assert_eq!(quoted_range("cafe\u{301} team", "led a team"), None);
    assert_eq!(quoted_range("cafe\u{301} team", "\u{200b}"), None);
    // A letter without its accent is not in the cleaned text.
    assert_eq!(quoted_range("cafe\u{301}", "cafe"), None);
}

proptest! {
    #[test]
    fn a_full_quote_of_any_cleaned_answer_is_found(
        chars in prop::collection::vec(prop_oneof![
            any::<char>(),
            prop::sample::select(vec![
                'e', '\u{301}', '\u{327}', '\u{338}', '\u{200b}', '\u{200c}', '\u{200d}', '\n', '\r',
                '<', '=', '\u{1100}', '\u{1161}', '\u{11a8}', '\u{958}', '\u{f73}', '\u{1f469}',
            ]),
        ], 1..60)
    ) {
        let stored: String = chars.into_iter().filter(|c| *c != '\0').collect();
        let clean = |text: &str| sanitize(text, usize::MAX).text;
        let (_, answer) = input_for(&question(1), vec![stored.clone()], None).provider_input();
        let answer: serde_json::Value = serde_json::from_str(&answer).unwrap();
        let quote = clean(answer["answer"][0]["text"].as_str().unwrap());
        prop_assume!(!quote.is_empty());
        let (start, end) = quoted_range(&stored, &quote).expect("the whole answer is quoted");
        let slice: String = stored.chars().skip(start as usize).take((end - start) as usize).collect();
        prop_assert_eq!(clean(&slice.replace('\r', "")), quote);
    }
}

#[test]
fn a_mark_that_opens_a_line_survives_cleaning() {
    let text = "a\n\u{301}b\t\u{200d}\u{327}\u{307}c";
    let (_, answer) = input_for(&question(1), vec![text.into()], None).provider_input();
    let sent: serde_json::Value =
        serde_json::from_str(&sanitize(&answer, usize::MAX).text).unwrap();
    assert_eq!(sent["answer"][0]["text"], sanitize(text, usize::MAX).text);
}

#[test]
fn duplicate_or_missing_criteria_cannot_be_credited() {
    let q = question(2);
    let input = input_for(&q, vec!["Example".into()], None);
    let row = json!({"criterion_id": q.criteria[0].id, "met":false,"evidence":[]});
    for criteria in [json!([row]), json!([row, row])] {
        assert!(
            evaluate(
                &input,
                &json!({"criteria":criteria,"vague":false}),
                &[Uuid::nil()]
            )
            .is_none()
        );
    }
}
