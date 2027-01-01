//! Runner item validation and revision ordering (§7.5).

use ats_core::assessments::scoring::{Answer, Answers};
use ats_core::assessments::templates::{Choice, Question, QuestionType, TemplateKind};
use ats_core::ids::{AssessmentOptionId, AssessmentQuestionId};
use proptest::prelude::*;

fn question() -> Question {
    Question {
        id: AssessmentQuestionId::new(),
        kind: QuestionType::MultipleChoice,
        prompt: "Choose".into(),
        options: [true, false]
            .map(|correct| Choice {
                id: AssessmentOptionId::new(),
                label: "Option".into(),
                correct,
            })
            .into(),
        points: 1,
        knockout: None,
    }
}

#[test]
fn invalid_answers_cannot_replace_a_saved_item() {
    let question = question();
    let item = question.id.as_uuid().to_string();
    let option_id = question.options[0].id;
    let mut answers = Answers::default();
    let save = |answers: &mut Answers, answer| {
        answers.save(
            TemplateKind::Questionnaire,
            std::slice::from_ref(&question),
            &item,
            answer,
        )
    };
    let valid = Answer::MultipleChoice {
        revision: 1,
        option_ids: vec![option_id],
    };
    assert!(save(&mut answers, valid.clone()).is_ok());
    for invalid in [
        Answer::SingleChoice {
            revision: 2,
            option_id,
        },
        Answer::MultipleChoice {
            revision: 2,
            option_ids: vec![option_id, option_id],
        },
        Answer::MultipleChoice {
            revision: 2,
            option_ids: vec![AssessmentOptionId::new()],
        },
        Answer::MultipleChoice {
            revision: 2,
            option_ids: vec![],
        },
        Answer::MultipleChoice {
            revision: 0,
            option_ids: vec![option_id],
        },
    ] {
        assert!(save(&mut answers, invalid).is_err());
    }
    assert!(
        answers
            .save(
                TemplateKind::Questionnaire,
                &[question],
                "unknown",
                valid.clone()
            )
            .is_err()
    );
    assert!(answers.get(&item) == Some(&valid));
}

#[test]
fn disc_needs_all_twenty_four_blocks() {
    use ats_core::assessments::disc::{INSTRUMENT_V1, calculate};

    let mut answers = Answers::default();
    let expected = INSTRUMENT_V1.blocks.each_ref().map(|block| {
        assert_eq!(answers.disc_vector(), None);
        let [most, least, ..] = block.statement_ids;
        let answer = Answer::Disc {
            revision: 1,
            most: most.into(),
            least: least.into(),
        };
        answers
            .save(TemplateKind::Disc, &[], block.id, answer)
            .unwrap();
        INSTRUMENT_V1.answer(block.id, most, least).unwrap()
    });
    assert_eq!(answers.disc_vector(), Some(calculate(&expected)));
}

#[test]
fn disc_picks_must_be_distinct_and_from_the_same_block() {
    let mut answers = Answers::default();
    for least in ["b01s1", "b02s1", "unknown"] {
        let answer = Answer::Disc {
            revision: 1,
            most: "b01s1".into(),
            least: least.into(),
        };
        assert!(
            answers
                .save(TemplateKind::Disc, &[], "b01", answer)
                .is_err()
        );
    }
    let answer = Answer::Disc {
        revision: 1,
        most: "b01s1".into(),
        least: "b01s2".into(),
    };
    assert!(answers.save(TemplateKind::Disc, &[], "b01", answer).is_ok());
}

proptest! {
    #[test]
    fn the_first_answer_at_the_highest_revision_wins(
        changes in prop::collection::vec((1u64..20, any::<bool>()), 1..50)
    ) {
        let question = question();
        let item = question.id.as_uuid().to_string();
        let mut answers = Answers::default();
        let mut expected = 0;
        let mut selected = None;
        for (revision, alternate) in changes {
            let option_id = question.options[usize::from(alternate)].id;
            let answer = Answer::MultipleChoice { revision, option_ids: vec![option_id] };
            if revision > expected {
                expected = revision;
                selected = Some(answer.clone());
            }
            let saved = answers.save(TemplateKind::Technical, std::slice::from_ref(&question), &item, answer).unwrap();
            prop_assert_eq!(saved, expected);
            prop_assert!(answers.get(&item) == selected.as_ref());
        }
    }
}
