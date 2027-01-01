//! The public item projection must be independent of every scoring field (ADR 0013 A6).

use ats_core::assessments::runner_items::items;
use ats_core::assessments::templates::{Choice, Knockout, Question, QuestionType, TemplateKind};
use ats_core::ids::{AssessmentOptionId, AssessmentQuestionId};

#[test]
fn changing_keys_and_points_cannot_change_the_public_bytes() {
    let mut question = Question {
        id: AssessmentQuestionId::new(),
        kind: QuestionType::SingleChoice,
        prompt: "Choose one".into(),
        options: [true, false]
            .map(|correct| Choice {
                id: AssessmentOptionId::new(),
                label: "Option".into(),
                correct,
            })
            .into(),
        points: 10,
        knockout: None,
    };
    let serialize = |question: &Question| {
        serde_json::to_vec(&items(
            TemplateKind::Technical,
            std::slice::from_ref(question),
        ))
        .unwrap()
    };
    let before = serialize(&question);
    let expected = serde_json::json!([{
        "id": question.id,
        "type": "single_choice",
        "prompt": "Choose one",
        "options": [
            {"id": question.options[0].id, "label": "Option"},
            {"id": question.options[1].id, "label": "Option"}
        ]
    }]);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&before).unwrap(),
        expected
    );
    question.points = 5;
    question.options[0].correct = false;
    question.options[1].correct = true;
    assert_eq!(serialize(&question), before);
    question.points = 0;
    question.options[1].correct = false;
    question.knockout = Some(Knockout {
        disqualifying_option_ids: vec![question.options[0].id],
    });
    assert_eq!(serialize(&question), before);
}

#[test]
fn disc_blocks_expose_only_opaque_ids_in_instrument_order() {
    let value = serde_json::to_value(items(TemplateKind::Disc, &[])).unwrap();
    let blocks = value.as_array().unwrap();
    assert_eq!(blocks.len(), 24);
    for (index, block) in blocks.iter().enumerate() {
        let id = format!("b{:02}", index + 1);
        assert_eq!(
            *block,
            serde_json::json!({
                "id": id,
                "statements": (1..=4).map(|n| format!("{id}s{n}")).collect::<Vec<_>>()
            })
        );
    }
}

#[test]
fn runner_responses_have_no_scoring_fields() {
    let core = include_str!("../src/assessments/runner.rs");
    let mut source = include_str!("../src/assessments/runner_items.rs").to_owned();
    for (file, name) in [
        (core, "RunnerState"),
        (core, "RunnerAssessment"),
        (core, "RunnerNotice"),
        (core, "SubmitStatus"),
    ] {
        let declaration = file.split_once(&format!("pub struct {name}")).unwrap().1;
        source.push_str(declaration.split_once("\n}").unwrap().0);
    }
    for name in [
        "correct",
        "points",
        "knockout",
        "disqualifying_option_ids",
        "passing_score",
        "advance_to_stage_id",
        "dimension",
        "earned_points",
        "total_points",
        "knockout_flagged",
        "passed",
        "score",
        "progression",
        "disc_d",
        "disc_i",
        "disc_s",
        "disc_c",
    ] {
        assert!(
            !source.lines().any(|line| line
                .trim()
                .trim_start_matches("pub ")
                .split_once(':')
                .is_some_and(|(field, _)| field.trim() == name)),
            "{name}"
        );
    }
}
