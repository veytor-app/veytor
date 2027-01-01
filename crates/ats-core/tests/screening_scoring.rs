//! The scoring contract is independent of the channel and message IDs.
use ats_core::messaging::scoring::{AnswerPart, evaluate, input_for};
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
    fn typed_and_transcribed_text_share_the_same_provider_input(text in ".{1,200}") {
        let q = question(1);
        let typed = input_for(&q, vec![text.clone()], None);
        let transcript = input_for(&q, vec![text.clone()], None);
        prop_assert_eq!(typed.provider_input(), transcript.provider_input());
        prop_assert_eq!(typed.answer, vec![AnswerPart { ordinal: 1, text }]);
    }
}
