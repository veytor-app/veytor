//! A job's screening questions (spec §5.2, §7.4, decision P7): the typed content of the
//! `questions` column, its validation, and the legal guardrail that every text of it passes.
//!
//! A screening question is a question to a candidate in the employer's name, like a knockout
//! question, so each question's `text`, each criterion's `text`, and the `follow_up` are checked
//! with the rules of scope `all` and the knockout rules of the job's language and country. A
//! criterion says what an answer is rewarded for, so one that rewards a protected characteristic
//! is refused as a question about one is. The texts are staff free text: no `Debug` output, error,
//! or audit row carries them.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::accounts::has_control_characters;
use crate::country_packs::{CountryCode, FieldKind, Severity};
use crate::jobs::JobLanguage;
use crate::jobs::drafts::JobIssue;
use crate::jobs::guardrail::{CheckedField, Finding, JobGuardrail};

pub const MIN_QUESTIONS: usize = 1;
pub const MAX_QUESTIONS: usize = 10;
pub const MAX_QUESTION_CHARS: usize = 500;
pub const MIN_CRITERIA: usize = 1;
pub const MAX_CRITERIA: usize = 5;
pub const MAX_CRITERION_CHARS: usize = 200;
pub const MAX_FOLLOW_UP_CHARS: usize = 300;

/// What a good answer contains.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScreeningCriterion {
    pub id: Uuid,
    pub text: String,
}

/// One question of a set.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScreeningQuestion {
    pub id: Uuid,
    pub text: String,
    pub criteria: Vec<ScreeningCriterion>,
    /// The probe sent when the answer is vague; `None` means the pack's default probe.
    #[serde(default)]
    pub follow_up: Option<String>,
}

// The texts are staff free text (spec §4): `Debug` shows the shape only.
impl fmt::Debug for ScreeningCriterion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScreeningCriterion")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for ScreeningQuestion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScreeningQuestion")
            .field("id", &self.id)
            .field("criteria", &self.criteria.len())
            .finish_non_exhaustive()
    }
}

/// A criterion as a request gives it; the server assigns a missing ID.
#[derive(Clone, Default)]
pub struct CriterionInput {
    pub id: Option<Uuid>,
    pub text: String,
}

/// A question as a request gives it.
#[derive(Clone, Default)]
pub struct QuestionInput {
    pub id: Option<Uuid>,
    pub text: String,
    pub criteria: Vec<CriterionInput>,
    pub follow_up: Option<String>,
}

impl fmt::Debug for QuestionInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuestionInput").finish_non_exhaustive()
    }
}

fn issue(pointer: String, code: &'static str, message: &'static str) -> JobIssue {
    JobIssue {
        pointer,
        code,
        message,
    }
}

/// `value` trimmed when it has `1..=max` characters and no control character; the issue
/// otherwise.
fn text(
    value: &str,
    max: usize,
    pointer: String,
    length_code: &'static str,
    length_message: &'static str,
    issues: &mut Vec<JobIssue>,
) -> Option<String> {
    let trimmed = value.trim();
    if !(1..=max).contains(&trimmed.chars().count()) {
        issues.push(issue(pointer, length_code, length_message));
        None
    } else if has_control_characters(trimmed) {
        issues.push(issue(
            pointer,
            "text.control_characters",
            "Remove control characters.",
        ));
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// Trims and checks a set of questions (spec §5.2), assigning an ID to each question and
/// criterion that has none. An empty `follow_up` counts as absent. No issue echoes a text.
pub fn validate(questions: Vec<QuestionInput>) -> Result<Vec<ScreeningQuestion>, Vec<JobIssue>> {
    let mut issues = Vec::new();
    if !(MIN_QUESTIONS..=MAX_QUESTIONS).contains(&questions.len()) {
        issues.push(issue(
            "/questions".to_owned(),
            "questions.count",
            "A job has 1 to 10 screening questions.",
        ));
        return Err(issues);
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(questions.len());
    for (i, question) in questions.into_iter().enumerate() {
        let base = format!("/questions/{i}");
        if let Some(id) = question.id
            && !seen.insert(id)
        {
            issues.push(issue(
                format!("{base}/id"),
                "question.duplicate_id",
                "Two questions have the same ID.",
            ));
        }
        let question_text = text(
            &question.text,
            MAX_QUESTION_CHARS,
            format!("{base}/text"),
            "question.invalid_length",
            "Enter a question of 1 to 500 characters.",
            &mut issues,
        );
        if !(MIN_CRITERIA..=MAX_CRITERIA).contains(&question.criteria.len()) {
            issues.push(issue(
                format!("{base}/criteria"),
                "criteria.count",
                "A question has 1 to 5 criteria.",
            ));
        }
        let mut criteria = Vec::new();
        let mut criterion_ids = BTreeSet::new();
        for (j, criterion) in question.criteria.into_iter().enumerate() {
            let pointer = format!("{base}/criteria/{j}");
            if let Some(id) = criterion.id
                && !criterion_ids.insert(id)
            {
                issues.push(issue(
                    format!("{pointer}/id"),
                    "criterion.duplicate_id",
                    "Two criteria of a question have the same ID.",
                ));
            }
            if let Some(criterion_text) = text(
                &criterion.text,
                MAX_CRITERION_CHARS,
                format!("{pointer}/text"),
                "criterion.invalid_length",
                "Enter a criterion of 1 to 200 characters.",
                &mut issues,
            ) {
                criteria.push(ScreeningCriterion {
                    id: criterion.id.unwrap_or_else(Uuid::new_v4),
                    text: criterion_text,
                });
            }
        }
        let follow_up = match question.follow_up.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(value) => text(
                value,
                MAX_FOLLOW_UP_CHARS,
                format!("{base}/follow_up"),
                "follow_up.invalid_length",
                "Enter a follow-up of 1 to 300 characters, or leave it out.",
                &mut issues,
            ),
        };
        if let Some(question_text) = question_text {
            out.push(ScreeningQuestion {
                id: question.id.unwrap_or_else(Uuid::new_v4),
                text: question_text,
                criteria,
                follow_up,
            });
        }
    }
    if issues.is_empty() {
        Ok(out)
    } else {
        Err(issues)
    }
}

/// The guardrail's findings on every text of `questions`, in the order of the set: each
/// question, its criteria, then its follow-up. The pointers are the request's:
/// `/questions/<i>/text`, `/questions/<i>/criteria/<j>/text`, `/questions/<i>/follow_up`.
pub fn check(
    questions: &[ScreeningQuestion],
    language: JobLanguage,
    country: CountryCode,
) -> Vec<Finding> {
    let mut fields = Vec::new();
    for (i, question) in questions.iter().enumerate() {
        fields.push(CheckedField {
            pointer: format!("/questions/{i}/text"),
            text: &question.text,
            kind: FieldKind::KnockoutQuestion,
        });
        for (j, criterion) in question.criteria.iter().enumerate() {
            fields.push(CheckedField {
                pointer: format!("/questions/{i}/criteria/{j}/text"),
                text: &criterion.text,
                kind: FieldKind::KnockoutQuestion,
            });
        }
        if let Some(follow_up) = &question.follow_up {
            fields.push(CheckedField {
                pointer: format!("/questions/{i}/follow_up"),
                text: follow_up,
                kind: FieldKind::KnockoutQuestion,
            });
        }
    }
    JobGuardrail::check_fields(&fields, language, country)
}

/// Whether any finding refuses the write: a `block` finding.
pub fn blocks(findings: &[Finding]) -> bool {
    findings.iter().any(|f| f.severity == Severity::Block)
}

#[cfg(test)]
mod tests;
