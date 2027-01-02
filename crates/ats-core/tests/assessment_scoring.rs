//! Independent reference for the all-or-nothing points and incomplete rules (§7.7).

use std::collections::BTreeMap;

use ats_core::assessments::scoring::{Answer, score};
use ats_core::assessments::templates::{Choice, Knockout, Question, QuestionType};
use ats_core::ids::{AssessmentOptionId, AssessmentQuestionId};
use proptest::prelude::*;

proptest! {
    #[test]
    fn scoring_agrees_with_a_bitmask_reference(
        cases in prop::collection::vec((1u8..16, 0u8..16, 0u8..16, 1u8..=10), 1..=100),
        threshold in 0u8..=100,
    ) {
        let mut questions = Vec::new();
        let mut answers = BTreeMap::new();
        let mut total = 0;
        let mut earned = 0;
        let mut any_scored = false;
        let mut missing_knockout = false;
        let mut flagged = false;
        for (correct, selected, disqualifying, points) in cases {
            let (correct, selected, points) = if disqualifying == 0 {
                (correct, selected, points)
            } else {
                (0, selected & selected.wrapping_neg(), 0)
            };
            let id = AssessmentQuestionId::new();
            let options: Vec<_> = (0..4).map(|index| Choice {
                id: AssessmentOptionId::new(),
                label: index.to_string(),
                correct: correct & (1 << index) != 0,
            }).collect();
            let ids = |mask: u8| options.iter().enumerate()
                .filter_map(|(index, choice)| (mask & (1 << index) != 0).then_some(choice.id))
                .collect::<Vec<_>>();
            if selected != 0 && disqualifying != 0 {
                answers.insert(id, Answer::SingleChoice { revision: 1, option_id: ids(selected)[0] });
            } else if selected != 0 {
                let mut option_ids = ids(selected);
                option_ids.reverse();
                answers.insert(id, Answer::MultipleChoice { revision: 1, option_ids });
            }
            let knockout = (disqualifying != 0).then(|| Knockout {
                disqualifying_option_ids: ids(disqualifying),
            });
            questions.push(Question {
                id, kind: if disqualifying == 0 { QuestionType::MultipleChoice } else { QuestionType::SingleChoice }, prompt: "Question".into(),
                options, points, knockout,
            });
            total += i32::from(points);
            if correct == selected {
                earned += i32::from(points);
            }
            any_scored |= points > 0 && selected != 0;
            missing_knockout |= disqualifying != 0 && selected == 0;
            flagged |= selected & disqualifying != 0;
        }
        let result = score(&questions, &answers, (total > 0).then_some(threshold));
        prop_assert_eq!(result.total_points, total);
        prop_assert_eq!(result.earned_points, earned);
        prop_assert_eq!(result.knockout_flagged, flagged);
        prop_assert_eq!(result.passed, (any_scored && !missing_knockout)
            .then_some(earned * 100 >= total * i32::from(threshold)));
    }
}
