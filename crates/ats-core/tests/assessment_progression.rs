use ats_core::assessments::progression::{LockedPipeline, Progression, decide};
use ats_core::assessments::scoring::{Score, score};
use ats_core::assessments::templates::TemplateKind;
use ats_core::ids::{PipelineStageId, StageTransitionId};
use ats_core::jobs::JobStatus;

fn pipeline() -> LockedPipeline<'static> {
    let invited = StageTransitionId::new();
    LockedPipeline {
        invited_transition: invited,
        latest_transition: invited,
        current_position: "C",
        target: PipelineStageId::new(),
        target_position: "O",
        target_category: "active",
        target_archived: false,
        job_status: JobStatus::Open,
        held: false,
    }
}

#[test]
fn empty_attempt_never_advances_even_at_zero() {
    let result = score(&[], &Default::default(), Some(0));
    assert_eq!(
        decide(TemplateKind::Technical, Some(0), &result, &pipeline()),
        Some(Progression::Incomplete)
    );
}

fn passing() -> Score {
    Score {
        total_points: 10,
        earned_points: 10,
        knockout_flagged: false,
        passed: Some(true),
    }
}

fn outcome(result: &Score, state: &LockedPipeline<'_>) -> Option<Progression> {
    decide(TemplateKind::Questionnaire, Some(70), result, state)
}

#[test]
fn unanswered_knockout_precedes_even_a_flagged_answer() {
    use ats_core::assessments::scoring::Answer;
    use ats_core::assessments::templates::{Choice, Knockout, Question, QuestionType};
    use ats_core::ids::{AssessmentOptionId, AssessmentQuestionId};

    let question = |points, knockout: bool| {
        let id = AssessmentOptionId::new();
        Question {
            id: AssessmentQuestionId::new(),
            kind: QuestionType::SingleChoice,
            prompt: "Question".into(),
            options: vec![
                Choice {
                    id,
                    label: "Yes".into(),
                    correct: !knockout,
                },
                Choice {
                    id: AssessmentOptionId::new(),
                    label: "No".into(),
                    correct: false,
                },
            ],
            points,
            knockout: knockout.then(|| Knockout {
                disqualifying_option_ids: vec![id],
            }),
        }
    };
    let questions = [question(10, false), question(0, true), question(0, true)];
    let answer = |q: &Question| {
        (
            q.id,
            Answer::SingleChoice {
                revision: 1,
                option_id: q.options[0].id,
            },
        )
    };
    let answers = [answer(&questions[0]), answer(&questions[1])].into();
    let result = score(&questions, &answers, Some(70));
    assert!(result.knockout_flagged);
    assert_eq!(result.earned_points, 10);
    assert_eq!(outcome(&result, &pipeline()), Some(Progression::Incomplete));
    let unscored = score(
        &questions,
        &[answer(&questions[1]), answer(&questions[2])].into(),
        Some(70),
    );
    assert_eq!(
        outcome(&unscored, &pipeline()),
        Some(Progression::Incomplete)
    );
}

#[test]
fn checks_each_outcome_in_priority_order() {
    let mut state = pipeline();
    let mut result = passing();
    assert_eq!(
        outcome(&result, &state),
        Some(Progression::Advanced(state.target))
    );
    state.held = true;
    assert_eq!(outcome(&result, &state), Some(Progression::Held));
    for status in [
        JobStatus::Draft,
        JobStatus::PendingApproval,
        JobStatus::Closed,
        JobStatus::Filled,
    ] {
        state.job_status = status;
        assert_eq!(outcome(&result, &state), Some(Progression::JobNotOpen));
    }
    state.target_archived = true;
    assert_eq!(
        outcome(&result, &state),
        Some(Progression::TargetUnavailable)
    );
    state.latest_transition = StageTransitionId::new();
    assert_eq!(outcome(&result, &state), Some(Progression::StageLeft));
    result.passed = Some(false);
    assert_eq!(outcome(&result, &state), Some(Progression::NotPassed));
    result.knockout_flagged = true;
    assert_eq!(outcome(&result, &state), Some(Progression::Knockout));
    result.passed = None;
    assert_eq!(outcome(&result, &state), Some(Progression::Incomplete));
}

#[test]
fn returning_to_the_invited_stage_does_not_restore_the_invited_transition() {
    let mut state = pipeline();
    state.latest_transition = StageTransitionId::new();
    assert_eq!(outcome(&passing(), &state), Some(Progression::StageLeft));
}

#[test]
fn unavailable_targets_include_end_stages_and_non_forward_positions() {
    for (position, category) in [
        ("C", "active"),
        ("B", "active"),
        ("x", "hired"),
        ("y", "rejected"),
    ] {
        let mut state = pipeline();
        state.target_position = position;
        state.target_category = category;
        assert_eq!(
            outcome(&passing(), &state),
            Some(Progression::TargetUnavailable)
        );
    }
}

#[test]
fn disc_and_unconfigured_scores_have_no_progression() {
    assert_eq!(
        decide(TemplateKind::Disc, Some(70), &passing(), &pipeline()),
        None
    );
    assert_eq!(
        decide(TemplateKind::Technical, None, &passing(), &pipeline()),
        None
    );
}

use proptest::prelude::*;

proptest! {
    #[test]
    fn only_the_first_applicable_rule_wins_and_only_a_forward_active_target_can_move(
        from in "[A-Za-z0-9]{0,4}[A-Za-z1-9]",
        to in "[A-Za-z0-9]{0,4}[A-Za-z1-9]",
        category in prop::sample::select(vec!["active", "hired", "rejected"]),
        archived in any::<bool>(), returned in any::<bool>(), held in any::<bool>(),
        status in prop::sample::select(JobStatus::ALL.to_vec()),
        passed in prop::option::of(any::<bool>()), flagged in any::<bool>(),
        configured in any::<bool>(), disc in any::<bool>(),
    ) {
        let mut state = pipeline();
        state.current_position = &from;
        state.target_position = &to;
        state.target_category = category;
        state.target_archived = archived;
        state.held = held;
        state.job_status = status;
        if returned { state.latest_transition = StageTransitionId::new(); }
        let result = Score { passed, knockout_flagged: flagged, ..passing() };
        let kind = if disc { TemplateKind::Disc } else { TemplateKind::Technical };
        let decision = decide(kind, configured.then_some(70), &result, &state);
        let rules = [
            (passed.is_none(), Progression::Incomplete),
            (flagged, Progression::Knockout),
            (passed == Some(false), Progression::NotPassed),
            (returned, Progression::StageLeft),
            (archived || category != "active" || to <= from, Progression::TargetUnavailable),
            (status != JobStatus::Open, Progression::JobNotOpen),
            (held, Progression::Held),
            (true, Progression::Advanced(state.target)),
        ];
        let expected = rules.into_iter().find(|(applies, _)| *applies).unwrap().1;
        prop_assert_eq!(decision, (configured && !disc).then_some(expected));
        if let Some(value) = decision {
            let stored = match value {
                Progression::Incomplete => "incomplete",
                Progression::Knockout => "knockout",
                Progression::NotPassed => "not_passed",
                Progression::StageLeft => "stage_left",
                Progression::TargetUnavailable => "target_unavailable",
                Progression::JobNotOpen => "job_not_open",
                Progression::Held => "held",
                Progression::Advanced(_) => "advanced",
            };
            prop_assert_eq!(value.as_str(), stored);
        }
        if let Some(Progression::Advanced(target)) = decision {
            prop_assert_eq!(target, state.target);
            prop_assert!(to > from && category == "active");
        }
    }
}
