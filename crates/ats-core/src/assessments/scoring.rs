//! Questionnaire and technical assessment results (§7.7).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::templates::Question;
use crate::ids::{AssessmentOptionId, AssessmentQuestionId};

/// The wire format also serves as the stored answer. Avoid logging free text.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Answer {
    SingleChoice {
        revision: u64,
        option_id: AssessmentOptionId,
    },
    MultipleChoice {
        revision: u64,
        option_ids: Vec<AssessmentOptionId>,
    },
    FreeText {
        revision: u64,
        text: String,
    },
    Disc {
        revision: u64,
        most: String,
        least: String,
    },
}

pub struct Score {
    pub total_points: i32,
    pub earned_points: i32,
    pub knockout_flagged: bool,
    pub passed: Option<bool>,
}

/// Answers have already been validated against this snapshot, including unique option IDs.
pub fn score(
    questions: &[Question],
    answers: &BTreeMap<AssessmentQuestionId, Answer>,
    passing_score: Option<u8>,
) -> Score {
    let mut total_points = 0;
    let mut earned_points = 0;
    let mut knockout_flagged = false;
    let mut missing_knockout = false;
    let mut answered_scored = false;
    for question in questions {
        let points = i32::from(question.points);
        total_points += points;
        let Some(answer) = answers.get(&question.id) else {
            missing_knockout |= question.knockout.is_some();
            continue;
        };
        let selected = match answer {
            Answer::SingleChoice { option_id, .. } => std::slice::from_ref(option_id),
            Answer::MultipleChoice { option_ids, .. } => option_ids.as_slice(),
            Answer::FreeText { .. } | Answer::Disc { .. } => continue,
        };
        if let Some(knockout) = &question.knockout {
            knockout_flagged |= selected
                .iter()
                .any(|id| knockout.disqualifying_option_ids.contains(id));
        }
        if points > 0 {
            answered_scored = true;
            if question
                .options
                .iter()
                .all(|choice| choice.correct == selected.contains(&choice.id))
            {
                earned_points += points;
            }
        }
    }
    let passed = passing_score
        .filter(|_| answered_scored && !missing_knockout)
        .map(|threshold| earned_points * 100 >= total_points * i32::from(threshold));
    Score {
        total_points,
        earned_points,
        knockout_flagged,
        passed,
    }
}
