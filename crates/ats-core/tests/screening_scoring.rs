//! The scoring contract is independent of the channel and message IDs.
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
