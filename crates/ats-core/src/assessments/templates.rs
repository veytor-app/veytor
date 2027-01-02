//! A business unit's assessment templates (spec §5.1, §7.2): the question rules (§5.1.1), the
//! legal guardrail over every text (§5.1.2), and the stored rows. Editing a template changes
//! future sends only.
//!
//! Every text here is staff free text (spec §4): the `Debug` output of these types leaves it
//! out.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use uuid::Uuid;

use crate::country_packs::{CountryCode, CountryPackRegistry, FieldKind, Severity};
use crate::db::DbError;
use crate::ids::{AssessmentOptionId, AssessmentQuestionId, BusinessUnitId};
use crate::jobs::JobLanguage;
use crate::jobs::drafts::{JobIssue, has_control_characters};
use crate::jobs::guardrail::{ComplianceReport, Finding, JobGuardrail};
use crate::repo::candidates::CreatedBy;
use crate::repo::{from_micros, micros, record_query, tenant_sql};
use crate::tenancy::TenantTx;

pub const MAX_TITLE_CHARS: usize = 120;
pub const MAX_INSTRUCTIONS_CHARS: usize = 5_000;
pub const MAX_TIME_LIMIT_MINUTES: i64 = 240;
pub const MAX_QUESTIONS: usize = 100;
pub const MAX_PROMPT_CHARS: usize = 2_000;
pub const MIN_OPTIONS: usize = 2;
pub const MAX_OPTIONS: usize = 10;
pub const MAX_LABEL_CHARS: usize = 500;
pub const MAX_POINTS: i64 = 100;
/// The one built-in instrument (spec §6.1).
pub const DISC_INSTRUMENT: &str = "talvoro-disc-v1";

/// What a template assesses. Fixed after creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TemplateKind {
    Questionnaire,
    Technical,
    Disc,
}

impl TemplateKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Questionnaire => "questionnaire",
            Self::Technical => "technical",
            Self::Disc => "disc",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [Self::Questionnaire, Self::Technical, Self::Disc]
            .into_iter()
            .find(|kind| kind.as_str() == value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionType {
    SingleChoice,
    MultipleChoice,
    FreeText,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub id: AssessmentOptionId,
    pub label: String,
    #[serde(default)]
    pub correct: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Knockout {
    pub disqualifying_option_ids: Vec<AssessmentOptionId>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub id: AssessmentQuestionId,
    #[serde(rename = "type")]
    pub kind: QuestionType,
    pub prompt: String,
    #[serde(default)]
    pub options: Vec<Choice>,
    #[serde(default)]
    pub points: u8,
    #[serde(default)]
    pub knockout: Option<Knockout>,
}

impl fmt::Debug for Choice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Choice")
            .field("id", &self.id)
            .field("correct", &self.correct)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for Question {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Question")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("options", &self.options)
            .field("points", &self.points)
            .finish_non_exhaustive()
    }
}

/// An option as a request gives it. A missing ID is assigned.
#[derive(Clone)]
pub struct ChoiceInput {
    pub id: Option<Uuid>,
    pub label: String,
    pub correct: bool,
}

/// A question as a request gives it. A missing ID is assigned.
#[derive(Clone)]
pub struct QuestionInput {
    pub id: Option<Uuid>,
    pub kind: QuestionType,
    pub prompt: String,
    pub options: Vec<ChoiceInput>,
    /// Wider than the stored type, so an out-of-range value is a validation issue.
    pub points: i64,
    pub disqualifying_option_ids: Option<Vec<Uuid>>,
}

/// What a creation gives, or what an edit gives over the stored template.
#[derive(Clone)]
pub struct TemplateInput {
    pub title: String,
    pub language: JobLanguage,
    pub instructions: String,
    pub time_limit_minutes: Option<i64>,
    pub questions: Vec<QuestionInput>,
}

/// An edit: a missing member keeps its value.
#[derive(Clone, Default)]
pub struct TemplatePatch {
    pub title: Option<String>,
    pub language: Option<JobLanguage>,
    pub instructions: Option<String>,
    /// `Some(None)` removes the limit.
    pub time_limit_minutes: Option<Option<i64>>,
    pub questions: Option<Vec<QuestionInput>>,
}

/// A template's validated content.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Content {
    pub title: String,
    pub language: JobLanguage,
    pub instructions: String,
    #[serde(default)]
    pub time_limit_minutes: Option<u16>,
    #[serde(default)]
    pub questions: Vec<Question>,
}

pub struct Template {
    pub id: crate::ids::AssessmentTemplateId,
    pub kind: TemplateKind,
    pub content: Content,
    pub archived_at: Option<Timestamp>,
    pub created_by: CreatedBy,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, thiserror::Error)]
pub enum TemplateError {
    #[error(transparent)]
    Database(#[from] DbError),
    #[error("assessment template not found")]
    NotFound,
    #[error("assessment template archived")]
    Archived,
    #[error("invalid template fields")]
    Invalid(Vec<JobIssue>),
    /// The legal guardrail's `block` findings; nothing was stored.
    #[error("the legal guardrail refused the template")]
    Blocked(Vec<Finding>),
}

impl From<sqlx::Error> for TemplateError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error.into())
    }
}

fn issue(pointer: impl Into<String>, code: &'static str, message: &'static str) -> JobIssue {
    JobIssue {
        pointer: pointer.into(),
        code,
        message,
    }
}

/// How one text field is checked, and the issue of a wrong length.
struct TextRule {
    min: usize,
    max: usize,
    multiline: bool,
    code: &'static str,
    message: &'static str,
}

const TITLE: TextRule = TextRule {
    min: 1,
    max: MAX_TITLE_CHARS,
    multiline: false,
    code: "assessment.title_length",
    message: "The title needs 1 to 120 characters.",
};
const INSTRUCTIONS: TextRule = TextRule {
    min: 0,
    max: MAX_INSTRUCTIONS_CHARS,
    multiline: true,
    code: "assessment.instructions_length",
    message: "The instructions have at most 5,000 characters.",
};
const PROMPT: TextRule = TextRule {
    min: 1,
    max: MAX_PROMPT_CHARS,
    multiline: true,
    code: "assessment.prompt_length",
    message: "A question needs 1 to 2,000 characters.",
};
const LABEL: TextRule = TextRule {
    min: 1,
    max: MAX_LABEL_CHARS,
    multiline: false,
    code: "assessment.option_label_length",
    message: "An option needs 1 to 500 characters.",
};

/// `value` trimmed; an issue when `rule` refuses its length or a control character.
fn text(value: &str, rule: &TextRule, pointer: String, issues: &mut Vec<JobIssue>) -> String {
    let value = value.trim();
    if !(rule.min..=rule.max).contains(&value.chars().count()) {
        issues.push(issue(pointer, rule.code, rule.message));
    } else if has_control_characters(value, rule.multiline) {
        issues.push(issue(
            pointer,
            "assessment.control_characters",
            "Remove control characters.",
        ));
    }
    value.to_owned()
}

/// Checks a whole template against the rules of spec §5.1 and §5.1.1, naming each refused field.
pub fn validate(kind: TemplateKind, input: TemplateInput) -> Result<Content, Vec<JobIssue>> {
    let mut issues = Vec::new();
    let title = text(&input.title, &TITLE, "/title".into(), &mut issues);
    let instructions = text(
        &input.instructions,
        &INSTRUCTIONS,
        "/instructions".into(),
        &mut issues,
    );
    let time_limit_minutes = match input.time_limit_minutes {
        Some(minutes) if (1..=MAX_TIME_LIMIT_MINUTES).contains(&minutes) => {
            u16::try_from(minutes).ok()
        }
        Some(_) => {
            issues.push(issue(
                "/time_limit_minutes",
                "assessment.time_limit_range",
                "The time limit is 1 to 240 minutes.",
            ));
            None
        }
        None => {
            if kind == TemplateKind::Technical {
                issues.push(issue(
                    "/time_limit_minutes",
                    "assessment.time_limit_required",
                    "A technical test needs a time limit.",
                ));
            }
            None
        }
    };

    let count = input.questions.len();
    let questions = if kind == TemplateKind::Disc {
        if count != 0 {
            issues.push(issue(
                "/questions",
                "assessment.questions_not_allowed",
                "A DISC profile uses the built-in instrument and takes no questions.",
            ));
        }
        Vec::new()
    } else if !(1..=MAX_QUESTIONS).contains(&count) {
        issues.push(issue(
            "/questions",
            "assessment.questions_count",
            "Send 1 to 100 questions.",
        ));
        Vec::new()
    } else {
        validate_questions(kind, input.questions, &mut issues)
    };

    if issues.is_empty() {
        Ok(Content {
            title,
            language: input.language,
            instructions,
            time_limit_minutes,
            questions,
        })
    } else {
        Err(issues)
    }
}

fn validate_questions(
    kind: TemplateKind,
    inputs: Vec<QuestionInput>,
    issues: &mut Vec<JobIssue>,
) -> Vec<Question> {
    let mut question_ids = BTreeSet::new();
    let mut option_ids = BTreeSet::new();
    let (mut scored, mut knockouts) = (false, false);
    let mut questions = Vec::with_capacity(inputs.len());
    for (index, input) in inputs.into_iter().enumerate() {
        let at = |member: &str| format!("/questions/{index}{member}");
        let id = input.id.unwrap_or_else(Uuid::new_v4);
        if !question_ids.insert(id) {
            issues.push(issue(
                at("/id"),
                "assessment.duplicate_id",
                "Each ID appears once.",
            ));
        }
        let prompt = text(&input.prompt, &PROMPT, at("/prompt"), issues);
        let choice = input.kind != QuestionType::FreeText;
        let options_count = input.options.len();
        if choice && !(MIN_OPTIONS..=MAX_OPTIONS).contains(&options_count) {
            issues.push(issue(
                at("/options"),
                "assessment.options_count",
                "A choice question has 2 to 10 options.",
            ));
        } else if !choice && options_count != 0 {
            issues.push(issue(
                at("/options"),
                "assessment.options_not_allowed",
                "A free text question has no options.",
            ));
        }
        let mut options = Vec::new();
        for (position, option) in input.options.into_iter().take(MAX_OPTIONS).enumerate() {
            let option_id = option.id.unwrap_or_else(Uuid::new_v4);
            if !option_ids.insert(option_id) {
                issues.push(issue(
                    at(&format!("/options/{position}/id")),
                    "assessment.duplicate_id",
                    "Each ID appears once.",
                ));
            }
            options.push(Choice {
                id: AssessmentOptionId::from_uuid(option_id),
                label: text(
                    &option.label,
                    &LABEL,
                    at(&format!("/options/{position}/label")),
                    issues,
                ),
                correct: option.correct,
            });
        }
        let points = u8::try_from(input.points)
            .ok()
            .filter(|points| i64::from(*points) <= MAX_POINTS);
        if points.is_none() {
            issues.push(issue(
                at("/points"),
                "assessment.points_range",
                "Points are 0 to 100.",
            ));
        }
        let correct = options.iter().filter(|option| option.correct).count();

        if let Some(disqualifying) = &input.disqualifying_option_ids {
            knockouts = true;
            if kind != TemplateKind::Questionnaire {
                issues.push(issue(
                    at("/knockout"),
                    "assessment.knockout_not_allowed",
                    "Only a questionnaire has knockout questions.",
                ));
            }
            if input.kind != QuestionType::SingleChoice {
                issues.push(issue(
                    at("/type"),
                    "assessment.knockout_type",
                    "A knockout question is single choice.",
                ));
            }
            if points.is_some_and(|points| points > 0) {
                issues.push(issue(
                    at("/points"),
                    "assessment.knockout_scored",
                    "A knockout question has no points.",
                ));
            }
            if correct > 0 {
                issues.push(issue(
                    at("/options"),
                    "assessment.knockout_correct",
                    "A knockout question has no correct option.",
                ));
            }
            let distinct: BTreeSet<&Uuid> = disqualifying.iter().collect();
            if disqualifying.is_empty()
                || distinct.len() != disqualifying.len()
                || disqualifying
                    .iter()
                    .any(|id| !options.iter().any(|option| option.id.as_uuid() == *id))
            {
                issues.push(issue(
                    at("/knockout/disqualifying_option_ids"),
                    "assessment.knockout_options",
                    "Name one or more options of this question, each once.",
                ));
            }
        } else if points.is_some_and(|points| points > 0) {
            scored = true;
            match input.kind {
                QuestionType::FreeText => issues.push(issue(
                    at("/points"),
                    "assessment.scored_free_text",
                    "A free text question has no points.",
                )),
                QuestionType::SingleChoice if correct != 1 => issues.push(issue(
                    at("/options"),
                    "assessment.correct_count",
                    "A scored single choice question has exactly one correct option.",
                )),
                QuestionType::MultipleChoice if correct == 0 => issues.push(issue(
                    at("/options"),
                    "assessment.correct_count",
                    "A scored question has at least one correct option.",
                )),
                QuestionType::SingleChoice | QuestionType::MultipleChoice => {}
            }
        } else if points == Some(0) && correct > 0 {
            issues.push(issue(
                at("/options"),
                "assessment.unscored_correct",
                "A question without points has no correct option.",
            ));
        }

        questions.push(Question {
            id: AssessmentQuestionId::from_uuid(id),
            kind: input.kind,
            prompt,
            options,
            points: points.unwrap_or(0),
            knockout: input.disqualifying_option_ids.map(|ids| Knockout {
                disqualifying_option_ids: ids
                    .into_iter()
                    .map(AssessmentOptionId::from_uuid)
                    .collect(),
            }),
        });
    }
    match kind {
        TemplateKind::Technical if !scored => issues.push(issue(
            "/questions",
            "assessment.scored_question_required",
            "A technical test needs a scored question.",
        )),
        TemplateKind::Questionnaire if !scored && !knockouts => issues.push(issue(
            "/questions",
            "assessment.scored_or_knockout_required",
            "A questionnaire needs a scored or a knockout question.",
        )),
        _ => {}
    }
    questions
}

/// The legal guardrail over a template (spec §5.1.2) with the packs of `countries`, each with
/// the baseline. Every text is checked as a knockout question is, in both languages whatever the
/// template's label: `block` rules of both apply, `warn` rules of the label only. Findings are
/// merged, one per rule, pointer, and range.
pub fn check(content: &Content, countries: &[CountryCode]) -> ComplianceReport {
    check_fields(
        &content.title,
        &content.instructions,
        content.questions.iter().map(|q| {
            (
                q.prompt.as_str(),
                q.options.iter().map(|o| o.label.as_str()),
            )
        }),
        content.language,
        countries,
    )
}

fn check_fields<'a>(
    title: &'a str,
    instructions: &'a str,
    questions: impl Iterator<Item = (&'a str, impl Iterator<Item = &'a str>)>,
    label: JobLanguage,
    countries: &[CountryCode],
) -> ComplianceReport {
    let mut texts = vec![
        ("/title".to_owned(), title),
        ("/instructions".to_owned(), instructions),
    ];
    for (i, (prompt, options)) in questions.enumerate() {
        texts.push((format!("/questions/{i}/prompt"), prompt));
        for (j, option) in options.enumerate() {
            texts.push((format!("/questions/{i}/options/{j}/label"), option));
        }
    }
    let mut findings = Vec::new();
    for (pointer, text) in texts {
        let mut found = BTreeMap::new();
        for &country in countries {
            for &language in JobLanguage::ALL {
                for finding in
                    JobGuardrail::check_text(text, country, FieldKind::KnockoutQuestion, language)
                {
                    if finding.severity != Severity::Block && language != label {
                        continue;
                    }
                    let span = finding
                        .text
                        .as_ref()
                        .map_or((0, 0), |at| (at.start, at.end));
                    found.entry((span, finding.rule_id)).or_insert(finding);
                }
            }
        }
        findings.extend(found.into_values().map(|mut finding| {
            finding.pointer.clone_from(&pointer);
            finding
        }));
    }
    let blocking = findings.iter().any(|f| f.severity == Severity::Block);
    ComplianceReport {
        rules_version: CountryPackRegistry::rules_version().to_owned(),
        findings,
        blocking,
    }
}

/// Refuses content with a `block` finding of the unit's pack (spec §5.1.2).
fn validate_for_save(
    kind: TemplateKind,
    input: TemplateInput,
    country: CountryCode,
) -> Result<Content, TemplateError> {
    // Validate and trim for storage, but locate refusals in the editor's original UTF-16 text.
    let content = validate(kind, input.clone()).map_err(TemplateError::Invalid)?;
    let report = check_fields(
        &input.title,
        &input.instructions,
        input.questions.iter().map(|q| {
            (
                q.prompt.as_str(),
                q.options.iter().map(|o| o.label.as_str()),
            )
        }),
        input.language,
        &[country],
    );
    if !report.blocking {
        return Ok(content);
    }
    Err(TemplateError::Blocked(
        report
            .findings
            .into_iter()
            .filter(|f| f.severity == Severity::Block)
            .collect(),
    ))
}

/// Where a page of templates ended: newest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    created_at: Timestamp,
    id: Uuid,
}

impl Cursor {
    pub fn encode(self) -> String {
        URL_SAFE_NO_PAD.encode(format!("{}:{}", self.created_at.as_microsecond(), self.id))
    }

    pub fn decode(text: &str) -> Option<Self> {
        let bytes = URL_SAFE_NO_PAD.decode(text).ok()?;
        let (micros, id) = std::str::from_utf8(&bytes).ok()?.split_once(':')?;
        Some(Self {
            created_at: Timestamp::from_microsecond(micros.parse().ok()?).ok()?,
            id: Uuid::try_parse(id).ok()?,
        })
    }
}

impl Template {
    pub fn cursor(&self) -> Cursor {
        Cursor {
            created_at: self.created_at,
            id: self.id.as_uuid(),
        }
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    kind: String,
    title: String,
    language: String,
    instructions: String,
    time_limit_minutes: Option<i16>,
    questions: Json<Vec<Question>>,
    created_by: String,
    archived_at: Option<i64>,
    created_at: i64,
    updated_at: i64,
}

impl TryFrom<Row> for Template {
    type Error = DbError;

    fn try_from(row: Row) -> Result<Self, DbError> {
        let invalid = |what: &str| DbError::Query(format!("invalid stored template {what}").into());
        Ok(Self {
            id: crate::ids::AssessmentTemplateId::from_uuid(row.id),
            kind: TemplateKind::parse(&row.kind).ok_or_else(|| invalid("kind"))?,
            content: Content {
                title: row.title,
                language: JobLanguage::parse(&row.language).ok_or_else(|| invalid("language"))?,
                instructions: row.instructions,
                time_limit_minutes: row
                    .time_limit_minutes
                    .map(|m| u16::try_from(m).map_err(|_| invalid("time limit")))
                    .transpose()?,
                questions: row.questions.0,
            },
            archived_at: row.archived_at.map(from_micros),
            created_by: CreatedBy::staff_from_json(&row.created_by)
                .ok_or_else(|| invalid("principal"))?,
            created_at: from_micros(row.created_at),
            updated_at: from_micros(row.updated_at),
        })
    }
}

macro_rules! columns {
    () => {
        "id, kind, title, language, instructions, time_limit_minutes, questions,
    created_by::text AS created_by,
    (extract(epoch FROM archived_at) * 1000000)::bigint AS archived_at,
    (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
    (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at"
    };
}

const GET: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM assessment_templates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3"
);

const GET_FOR_UPDATE: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM assessment_templates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
FOR UPDATE"
);

const GET_FOR_SHARE: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM assessment_templates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
FOR SHARE"
);

const LIST: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM assessment_templates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
  AND ($3::text IS NULL OR kind = $3)
  AND ($4 OR archived_at IS NULL)
  AND ($5::bigint IS NULL OR (created_at, id) < (to_timestamp($5::float8 / 1000000), $6::uuid))
ORDER BY created_at DESC, id DESC
LIMIT $7"
);

const INSERT: &str = concat!(
    "INSERT INTO assessment_templates
    (id, organization_id, business_unit_id, kind, title, language, instructions,
     time_limit_minutes, instrument, questions, created_by, created_at, updated_at)
VALUES ($3, $1, $2, $4, $5, $6, $7, $8, $9, $10, $11::jsonb,
    to_timestamp($12::float8 / 1000000), to_timestamp($12::float8 / 1000000))
RETURNING ",
    columns!()
);

const UPDATE: &str = concat!(
    "UPDATE assessment_templates
SET title = $4, language = $5, instructions = $6, time_limit_minutes = $7, questions = $8,
    updated_at = to_timestamp($9::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
RETURNING ",
    columns!()
);

const ARCHIVE: &str = concat!(
    "UPDATE assessment_templates
SET archived_at = to_timestamp($4::float8 / 1000000),
    updated_at = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
RETURNING ",
    columns!()
);

async fn fetch(
    tx: &mut TenantTx,
    sql: &'static str,
    unit: BusinessUnitId,
    id: crate::ids::AssessmentTemplateId,
) -> Result<Option<Template>, DbError> {
    sqlx::query_as::<_, Row>(&tenant_sql(sql))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?
        .map(Template::try_from)
        .transpose()
}

pub async fn get(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: crate::ids::AssessmentTemplateId,
) -> Result<Option<Template>, DbError> {
    fetch(tx, GET, unit, id).await
}

/// Keep the template stable while a stage configuration is checked under the job lock.
pub(crate) async fn for_stage(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: crate::ids::AssessmentTemplateId,
) -> Result<Option<Template>, DbError> {
    Ok(fetch(tx, GET_FOR_SHARE, unit, id)
        .await?
        .filter(|template| template.archived_at.is_none()))
}

/// Keep the snapshot stable through the invitation insert, including against archive.
pub async fn for_send(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: crate::ids::AssessmentTemplateId,
    countries: &[CountryCode; 2],
) -> Result<Template, TemplateError> {
    let template = fetch(tx, GET_FOR_SHARE, unit, id)
        .await?
        .ok_or(TemplateError::NotFound)?;
    if template.archived_at.is_some() {
        return Err(TemplateError::Archived);
    }
    check_snapshot(&template.content, countries)?;
    Ok(template)
}

/// Resend uses the immutable issuance snapshot, even after a library edit.
pub(crate) fn check_snapshot(
    content: &Content,
    countries: &[CountryCode; 2],
) -> Result<(), TemplateError> {
    let report = check(content, countries);
    if report.blocking {
        return Err(TemplateError::Blocked(
            report
                .findings
                .into_iter()
                .filter(|f| f.severity == Severity::Block)
                .collect(),
        ));
    }
    Ok(())
}

/// The unit's templates, newest first, archived ones only when asked for.
pub async fn list(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    kind: Option<TemplateKind>,
    include_archived: bool,
    after: Option<Cursor>,
    limit: i64,
) -> Result<Vec<Template>, DbError> {
    sqlx::query_as::<_, Row>(&tenant_sql(LIST))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(kind.map(TemplateKind::as_str))
        .bind(include_archived)
        .bind(after.map(|c| micros(c.created_at)))
        .bind(after.map(|c| c.id))
        .bind(limit)
        .fetch_all(tx.conn())
        .await?
        .into_iter()
        .map(Template::try_from)
        .collect()
}

/// A new template of the unit, checked with the pack of `country`, the unit's.
pub async fn create(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    country: CountryCode,
    kind: TemplateKind,
    input: TemplateInput,
    created_by: CreatedBy,
    at: Timestamp,
) -> Result<Template, TemplateError> {
    let content = validate_for_save(kind, input, country)?;
    // The organization is the first value: the row's policy refuses any other.
    record_query(INSERT);
    let row = sqlx::query_as::<_, Row>(INSERT)
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(crate::ids::AssessmentTemplateId::new().as_uuid())
        .bind(kind.as_str())
        .bind(&content.title)
        .bind(content.language.as_str())
        .bind(&content.instructions)
        .bind(
            content
                .time_limit_minutes
                .and_then(|m| i16::try_from(m).ok()),
        )
        .bind((kind == TemplateKind::Disc).then_some(DISC_INSTRUMENT))
        .bind(Json(&content.questions))
        .bind(created_by.to_json())
        .bind(micros(at))
        .fetch_one(tx.conn())
        .await?;
    Ok(row.try_into()?)
}

/// The members of `content` that differ from `before`, by name.
fn changed_fields(before: &Content, content: &Content) -> Vec<&'static str> {
    [
        ("title", before.title != content.title),
        ("language", before.language != content.language),
        ("instructions", before.instructions != content.instructions),
        (
            "time_limit_minutes",
            before.time_limit_minutes != content.time_limit_minutes,
        ),
        ("questions", before.questions != content.questions),
    ]
    .into_iter()
    .filter_map(|(name, changed)| changed.then_some(name))
    .collect()
}

fn inputs(questions: &[Question]) -> Vec<QuestionInput> {
    questions
        .iter()
        .map(|q| QuestionInput {
            id: Some(q.id.as_uuid()),
            kind: q.kind,
            prompt: q.prompt.clone(),
            options: q
                .options
                .iter()
                .map(|o| ChoiceInput {
                    id: Some(o.id.as_uuid()),
                    label: o.label.clone(),
                    correct: o.correct,
                })
                .collect(),
            points: i64::from(q.points),
            disqualifying_option_ids: q.knockout.as_ref().map(|k| {
                k.disqualifying_option_ids
                    .iter()
                    .map(|id| id.as_uuid())
                    .collect()
            }),
        })
        .collect()
}

/// Edits a template under its row lock, in a guarded transaction. The whole resulting template
/// is validated and checked again. Returns it with the names of the changed members; with none,
/// nothing is written.
pub async fn update(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    country: CountryCode,
    id: crate::ids::AssessmentTemplateId,
    patch: TemplatePatch,
    at: Timestamp,
) -> Result<(Template, Vec<&'static str>), TemplateError> {
    let stored = fetch(tx, GET_FOR_UPDATE, unit, id)
        .await?
        .ok_or(TemplateError::NotFound)?;
    if stored.archived_at.is_some() {
        return Err(TemplateError::Archived);
    }
    let before = &stored.content;
    let input = TemplateInput {
        title: patch.title.unwrap_or_else(|| before.title.clone()),
        language: patch.language.unwrap_or(before.language),
        instructions: patch
            .instructions
            .unwrap_or_else(|| before.instructions.clone()),
        time_limit_minutes: patch
            .time_limit_minutes
            .unwrap_or(before.time_limit_minutes.map(i64::from)),
        questions: patch.questions.unwrap_or_else(|| inputs(&before.questions)),
    };
    // Also with nothing changed: a template stored before a rule existed cannot be saved.
    let content = validate_for_save(stored.kind, input, country)?;
    let changed = changed_fields(before, &content);
    if changed.is_empty() {
        return Ok((stored, changed));
    }
    let row = sqlx::query_as::<_, Row>(&tenant_sql(UPDATE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(&content.title)
        .bind(content.language.as_str())
        .bind(&content.instructions)
        .bind(
            content
                .time_limit_minutes
                .and_then(|m| i16::try_from(m).ok()),
        )
        .bind(Json(&content.questions))
        .bind(micros(at))
        .fetch_one(tx.conn())
        .await?;
    Ok((row.try_into()?, changed))
}

/// Archives a template under its row lock. An archived one stays as it is, and the flag says
/// that nothing changed.
pub async fn archive(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: crate::ids::AssessmentTemplateId,
    at: Timestamp,
) -> Result<(Template, bool), TemplateError> {
    let stored = fetch(tx, GET_FOR_UPDATE, unit, id)
        .await?
        .ok_or(TemplateError::NotFound)?;
    if stored.archived_at.is_some() {
        return Ok((stored, false));
    }
    let row = sqlx::query_as::<_, Row>(&tenant_sql(ARCHIVE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(micros(at))
        .fetch_one(tx.conn())
        .await?;
    Ok((row.try_into()?, true))
}

#[cfg(test)]
mod tests;
