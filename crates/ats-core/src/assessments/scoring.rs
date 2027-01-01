//! Questionnaire and technical assessment results (§7.7).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::disc::{self, DiscVector, INSTRUMENT_V1};
use super::templates::{Question, QuestionType, TemplateKind};
use crate::ids::{AssessmentOptionId, AssessmentQuestionId};

/// The wire format also serves as the stored answer. Avoid logging free text.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(untagged, deny_unknown_fields)]
pub enum Answer {
    SingleChoice {
        #[schema(minimum = 1)]
        revision: u64,
        #[schema(value_type = String, format = "uuid")]
        option_id: AssessmentOptionId,
    },
    MultipleChoice {
        #[schema(minimum = 1)]
        revision: u64,
        #[schema(value_type = Vec<String>, min_items = 1, max_items = 10)]
        option_ids: Vec<AssessmentOptionId>,
    },
    FreeText {
        #[schema(minimum = 1)]
        revision: u64,
        #[schema(max_length = 5000)]
        text: String,
    },
    Disc {
        #[schema(minimum = 1)]
        revision: u64,
        most: String,
        least: String,
    },
}

impl Answer {
    pub fn revision(&self) -> u64 {
        match self {
            Self::SingleChoice { revision, .. }
            | Self::MultipleChoice { revision, .. }
            | Self::FreeText { revision, .. }
            | Self::Disc { revision, .. } => *revision,
        }
    }

    pub(super) fn validate(
        &self,
        kind: TemplateKind,
        questions: &[Question],
        item: &str,
    ) -> Result<(), InvalidAnswer> {
        if self.revision() == 0 {
            return Err(InvalidAnswer);
        }
        if kind == TemplateKind::Disc {
            let Answer::Disc { most, least, .. } = self else {
                return Err(InvalidAnswer);
            };
            INSTRUMENT_V1
                .answer(item, most, least)
                .map_err(|_| InvalidAnswer)?;
        } else {
            let question = questions
                .iter()
                .find(|q| q.id.to_string() == item)
                .ok_or(InvalidAnswer)?;
            if !self.fits(question) {
                return Err(InvalidAnswer);
            }
        }
        Ok(())
    }

    fn fits(&self, question: &Question) -> bool {
        let contains = |id| question.options.iter().any(|choice| choice.id == id);
        match (question.kind, self) {
            (QuestionType::SingleChoice, Self::SingleChoice { option_id, .. }) => {
                contains(*option_id)
            }
            (QuestionType::MultipleChoice, Self::MultipleChoice { option_ids, .. }) => {
                (1..=10).contains(&option_ids.len())
                    && option_ids
                        .iter()
                        .enumerate()
                        .all(|(index, id)| contains(*id) && !option_ids[..index].contains(id))
            }
            (QuestionType::FreeText, Self::FreeText { text, .. }) => {
                !text.contains('\0') && text.chars().count() <= 5000
            }
            _ => false,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("invalid assessment answer")]
pub struct InvalidAnswer;

/// The stored JSON object uses question UUIDs or the instrument's opaque block IDs.
#[derive(Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(transparent)]
pub struct Answers(BTreeMap<String, Answer>);

impl Answers {
    pub fn get(&self, item: &str) -> Option<&Answer> {
        self.0.get(item)
    }

    /// Validate even stale writes. The first answer at a given revision wins.
    pub fn save(
        &mut self,
        kind: TemplateKind,
        questions: &[Question],
        item: &str,
        answer: Answer,
    ) -> Result<u64, InvalidAnswer> {
        answer.validate(kind, questions, item)?;
        let revision = answer.revision();
        if let Some(previous) = self.get(item).filter(|old| old.revision() >= revision) {
            return Ok(previous.revision());
        }
        self.0.insert(item.to_owned(), answer);
        Ok(revision)
    }

    pub(super) fn entries(&self) -> impl Iterator<Item = (&str, &Answer)> {
        self.0.iter().map(|(item, answer)| (item.as_str(), answer))
    }

    pub(super) fn into_entries(self) -> BTreeMap<String, Answer> {
        self.0
    }

    pub fn score(&self, questions: &[Question], threshold: Option<u8>) -> Score {
        let selected = questions
            .iter()
            .filter_map(|question| {
                self.get(&question.id.to_string())
                    .map(|answer| (question.id, answer.clone()))
            })
            .collect();
        score(questions, &selected, threshold)
    }

    pub fn disc_vector(&self) -> Option<DiscVector> {
        let picks = INSTRUMENT_V1
            .blocks
            .iter()
            .map(|block| {
                let Answer::Disc { most, least, .. } = self.get(block.id)? else {
                    return None;
                };
                INSTRUMENT_V1.answer(block.id, most, least).ok()
            })
            .collect::<Option<Vec<_>>>()?;
        Some(disc::calculate(&picks.try_into().ok()?))
    }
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
