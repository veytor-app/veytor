//! Candidate-visible fields only. Scoring and staff views use the full snapshot.

use serde::Serialize;
use utoipa::ToSchema;

use super::disc::INSTRUMENT_V1;
use super::templates::{Question, QuestionType, TemplateKind};
use crate::ids::{AssessmentOptionId, AssessmentQuestionId};

#[derive(ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunnerQuestionType {
    SingleChoice,
    MultipleChoice,
    FreeText,
}

#[derive(Serialize, ToSchema)]
#[serde(untagged)]
pub enum RunnerItem {
    Question {
        #[schema(value_type = String, format = "uuid")]
        id: AssessmentQuestionId,
        #[serde(rename = "type")]
        #[schema(value_type = RunnerQuestionType)]
        kind: QuestionType,
        prompt: String,
        options: Vec<RunnerOption>,
    },
    Block {
        id: &'static str,
        statements: [&'static str; 4],
    },
}

#[derive(Serialize, ToSchema)]
pub struct RunnerOption {
    #[schema(value_type = String, format = "uuid")]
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
