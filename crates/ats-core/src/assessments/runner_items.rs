//! Candidate-visible fields only. Scoring and staff views use the full snapshot.

use serde::Serialize;

use super::disc::INSTRUMENT_V1;
use super::templates::{Question, QuestionType, TemplateKind};
use crate::ids::{AssessmentOptionId, AssessmentQuestionId};

#[derive(Serialize)]
#[serde(untagged)]
pub enum RunnerItem {
    Question {
        id: AssessmentQuestionId,
        #[serde(rename = "type")]
        kind: QuestionType,
        prompt: String,
        options: Vec<RunnerOption>,
    },
    Block {
        id: &'static str,
        statements: [&'static str; 4],
    },
}

#[derive(Serialize)]
pub struct RunnerOption {
    pub id: AssessmentOptionId,
    pub label: String,
}

pub fn items(kind: TemplateKind, questions: &[Question]) -> Vec<RunnerItem> {
    if kind == TemplateKind::Disc {
        return INSTRUMENT_V1
            .blocks
            .iter()
            .map(|block| RunnerItem::Block {
                id: block.id,
                statements: block.statement_ids,
            })
            .collect();
    }
    questions
        .iter()
        .map(|question| RunnerItem::Question {
            id: question.id,
            kind: question.kind,
            prompt: question.prompt.clone(),
            options: question
                .options
                .iter()
                .map(|choice| RunnerOption {
                    id: choice.id,
                    label: choice.label.clone(),
                })
                .collect(),
        })
        .collect()
}
