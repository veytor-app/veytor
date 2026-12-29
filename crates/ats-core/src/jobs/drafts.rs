//! Validating a job's content and a replacement of its openings (job requisitions spec §5.1 to
//! §5.3, §6.1, §7.1). These are the content writes; they never change a status (ADR 0005 §1).
//!
//! A draft needs only a title. Everything else is checked when it is given, and the readiness
//! for submission is checked later, at submission (S3). Every issue names its field with a JSON
//! pointer into the request and a stable code, and never echoes a submitted value.

use std::collections::BTreeSet;
use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::Timestamp;
use jiff::civil::Date;
use uuid::Uuid;

use super::{
    AutopilotMode, Criterion, DisqualifyingAnswer, JobContent, JobLanguage, KnockoutQuestion,
    Location, MAX_CITY_CHARS, MAX_CRITERIA, MAX_DEPARTMENT_CHARS, MAX_DESCRIPTION_CHARS,
    MAX_ITEM_DESCRIPTION_CHARS, MAX_KNOCKOUT_QUESTIONS, MAX_NAME_CHARS, MAX_OPENINGS,
    MAX_QUESTION_CHARS, MAX_SALARY_MINOR_UNITS, MAX_SCORECARD_ATTRIBUTES, MAX_TITLE_CHARS,
    MIN_OPENINGS, OpeningStatus, Requirements, Salary, SalaryPeriod, ScorecardAttribute,
    ScorecardTemplate, WorkplaceType,
};
use crate::country_packs::{CountryCode, CountryPackRegistry, Currency};
use crate::ids::{JobId, JobOpeningId};

/// One invalid field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobIssue {
    /// JSON pointer (RFC 6901) into the request body.
    pub pointer: String,
    /// A stable code the frontend translates, such as `requirements.weights_sum`.
    pub code: &'static str,
    /// `en-US`, safe to show; never the submitted value.
    pub message: &'static str,
}

fn issue(pointer: impl Into<String>, code: &'static str, message: &'static str) -> JobIssue {
    JobIssue {
        pointer: pointer.into(),
        code,
        message,
    }
}

/// A criterion as a request gives it. A missing ID is assigned.
#[derive(Clone, PartialEq, Eq)]
pub struct CriterionInput {
    pub id: Option<Uuid>,
    pub name: String,
    pub description: String,
    /// Wider than the stored type, so an out-of-range value is a validation issue.
    pub weight: i64,
    pub must_have: bool,
}

/// A knockout question as a request gives it. A missing ID is assigned.
#[derive(Clone, PartialEq, Eq)]
pub struct KnockoutQuestionInput {
    pub id: Option<Uuid>,
    pub question: String,
    pub disqualifying_answer: DisqualifyingAnswer,
}

/// A scorecard attribute as a request gives it. A missing ID is assigned.
#[derive(Clone, PartialEq, Eq)]
pub struct AttributeInput {
    pub id: Option<Uuid>,
    pub name: String,
    pub description: String,
    pub criterion_id: Option<Uuid>,
}

/// A job's whole content before validation: what a creation gives over the defaults, or what an
/// edit gives over the stored content.
#[derive(Clone, PartialEq, Eq)]
pub struct ContentInput {
    pub title: String,
    pub language: JobLanguage,
    pub contract_type: Option<String>,
    pub workplace_type: WorkplaceType,
    pub location_country_code: String,
    pub location_subdivision_code: Option<String>,
    pub location_city: Option<String>,
    pub location_postal_code: Option<String>,
    pub salary_min: Option<i64>,
    pub salary_max: Option<i64>,
    pub currency: String,
    pub salary_period: Option<SalaryPeriod>,
    pub description: String,
    pub department: Option<String>,
    pub criteria: Vec<CriterionInput>,
    pub knockout_questions: Vec<KnockoutQuestionInput>,
    pub scorecard_attributes: Vec<AttributeInput>,
    /// Any text, so a mode that does not exist yet is a validation issue.
    pub autopilot_mode: String,
    /// RFC 3339.
    pub valid_through: Option<String>,
}

impl fmt::Debug for ContentInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Staff free text never appears.
        f.debug_struct("ContentInput")
            .field("language", &self.language)
            .field("contract_type", &self.contract_type)
            .field("location_country_code", &self.location_country_code)
            .field("location_postal_code", &self.location_postal_code)
            .field("currency", &self.currency)
            .field("criteria", &self.criteria.len())
            .finish_non_exhaustive()
    }
}

impl ContentInput {
    /// The content of a new draft titled `title` in a unit of `country` whose currency is
    /// `currency` (spec §5.1 defaults): `en-US`, `onsite`, located in the unit's country, in the
    /// unit's currency, with no salary, no description, no criteria, and autopilot `off`.
    pub fn new(title: String, country: CountryCode, currency: Currency) -> Self {
        Self {
            title,
            language: JobLanguage::EnUs,
            contract_type: None,
            workplace_type: WorkplaceType::Onsite,
            location_country_code: country.as_str().to_owned(),
            location_subdivision_code: None,
            location_city: None,
            location_postal_code: None,
            salary_min: None,
            salary_max: None,
            currency: currency.as_str().to_owned(),
            salary_period: None,
            description: String::new(),
            department: None,
            criteria: Vec::new(),
            knockout_questions: Vec::new(),
            scorecard_attributes: Vec::new(),
            autopilot_mode: AutopilotMode::Off.as_str().to_owned(),
            valid_through: None,
        }
    }
}

impl JobContent {
    /// The stored content as an input, so an edit can change some fields and validate the whole.
    pub fn to_input(&self) -> ContentInput {
        ContentInput {
            title: self.title.clone(),
            language: self.language,
            contract_type: self.contract_type.clone(),
            workplace_type: self.workplace_type,
            location_country_code: self.location.country.as_str().to_owned(),
            location_subdivision_code: self.location.subdivision.clone(),
            location_city: self.location.city.clone(),
            location_postal_code: self.location.postal_code.clone(),
            salary_min: self.salary.map(|s| s.min_minor_units),
            salary_max: self.salary.map(|s| s.max_minor_units),
            currency: self.currency.as_str().to_owned(),
            salary_period: self.salary.map(|s| s.period),
            description: self.description.clone(),
            department: self.department.clone(),
            criteria: self
                .requirements
                .criteria
                .iter()
                .map(|c| CriterionInput {
                    id: Some(c.id),
                    name: c.name.clone(),
                    description: c.description.clone(),
                    weight: i64::from(c.weight),
                    must_have: c.must_have,
                })
                .collect(),
            knockout_questions: self
                .knockout_questions
                .iter()
                .map(|q| KnockoutQuestionInput {
                    id: Some(q.id),
                    question: q.question.clone(),
                    disqualifying_answer: q.disqualifying_answer,
                })
                .collect(),
            scorecard_attributes: self
                .scorecard_template
                .attributes
                .iter()
                .map(|a| AttributeInput {
                    id: Some(a.id),
                    name: a.name.clone(),
                    description: a.description.clone(),
                    criterion_id: a.criterion_id,
                })
                .collect(),
            autopilot_mode: self.autopilot_mode.as_str().to_owned(),
            valid_through: self.valid_through.map(|at| at.to_string()),
        }
    }
}

/// An RFC 3339 date and time of a four-digit year, cut to the database's microseconds.
pub fn parse_valid_through(value: &str) -> Option<Timestamp> {
    let at: Timestamp = value.parse().ok()?;
    let micros = Timestamp::from_microsecond(at.as_microsecond()).ok()?;
    (micros.as_second() >= 0).then_some(micros)
}

/// The issue for a `valid_through` that [`parse_valid_through`] rejects.
pub fn valid_through_issue() -> JobIssue {
    issue(
        "/valid_through",
        "valid_through.invalid",
        "Enter a date and time such as 2027-03-01T23:59:00Z.",
    )
}

const CONTROL_MESSAGE: &str = "Remove control characters.";

/// A bidi embedding, override or isolate control (U+202A to U+202E, U+2066 to U+2069). These are
/// format characters, so `char::is_control` misses them, yet they make text display in another
/// order than it is stored (`"evil\u{202E}fdp.exe"` shows as `evilexe.pdf`).
fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// Whether `value` has a character no job text keeps: a control character, NUL included (Postgres
/// refuses it in `text` and `jsonb`), or a bidi control. Multiline text keeps its line breaks
/// and tabs.
pub fn has_control_characters(value: &str, multiline: bool) -> bool {
    value.chars().any(|c| {
        is_bidi_control(c) || (c.is_control() && !(multiline && matches!(c, '\n' | '\r' | '\t')))
    })
}

/// The codes of a single-line field: its length issue, and its control characters issue.
struct LineCodes {
    pointer: String,
    length: &'static str,
    length_message: &'static str,
    control: &'static str,
}

/// `value` trimmed, if it has `1..=max` characters and no control character; otherwise the issue
/// is pushed.
fn line(value: &str, max: usize, codes: LineCodes, issues: &mut Vec<JobIssue>) -> Option<String> {
    let value = value.trim();
    if !(1..=max).contains(&value.chars().count()) {
        issues.push(issue(codes.pointer, codes.length, codes.length_message));
        None
    } else if has_control_characters(value, false) {
        issues.push(issue(codes.pointer, codes.control, CONTROL_MESSAGE));
        None
    } else {
        Some(value.to_owned())
    }
}

/// Pushes the issues of a multiline text: more than `max` characters, or a control character
/// other than a line break or a tab.
fn check_text(
    value: &str,
    max: usize,
    pointer: impl Into<String>,
    too_long: (&'static str, &'static str),
    control: &'static str,
    issues: &mut Vec<JobIssue>,
) {
    let pointer = pointer.into();
    if value.chars().count() > max {
        issues.push(issue(pointer.clone(), too_long.0, too_long.1));
    }
    if has_control_characters(value, true) {
        issues.push(issue(pointer, control, CONTROL_MESSAGE));
    }
}

/// Validates every field of `input` and reports every invalid one (spec §5.1 to §5.3, §6.1).
/// Missing criterion, question, and attribute IDs are assigned.
pub fn validate(input: ContentInput) -> Result<JobContent, Vec<JobIssue>> {
    let mut issues = Vec::new();

    let title = line(
        &input.title,
        MAX_TITLE_CHARS,
        LineCodes {
            pointer: "/title".to_owned(),
            length: "title.invalid_length",
            length_message: "Enter 1 to 200 characters.",
            control: "title.control_characters",
        },
        &mut issues,
    );

    let country = CountryCode::parse(&input.location_country_code);
    if country.is_none() {
        issues.push(issue(
            "/location_country_code",
            "location_country_code.unknown",
            "Choose an officially assigned ISO 3166-1 alpha-2 country code.",
        ));
    }
    if let (Some(country), Some(contract_type)) = (country, input.contract_type.as_deref())
        && !CountryPackRegistry::contract_types(country)
            .iter()
            .any(|kind| kind.id == contract_type)
    {
        issues.push(issue(
            "/contract_type",
            "contract_type.not_in_pack",
            "Choose a contract type of the job's country.",
        ));
    }
    if let (Some(country), Some(code)) = (country, input.location_subdivision_code.as_deref()) {
        match CountryPackRegistry::subdivision_country(code) {
            Some(of) if of == country => {}
            Some(_) => issues.push(issue(
                "/location_subdivision_code",
                "location_subdivision_code.not_in_country",
                "Choose a subdivision of the job's country.",
            )),
            None => issues.push(issue(
                "/location_subdivision_code",
                "location_subdivision_code.unknown",
                "Choose an ISO 3166-2 subdivision code from the list.",
            )),
        }
    }
    let city = match input.location_city.as_deref() {
        None => Some(None),
        Some(city) => line(
            city,
            MAX_CITY_CHARS,
            LineCodes {
                pointer: "/location_city".to_owned(),
                length: "location_city.invalid_length",
                length_message: "Enter 1 to 120 characters.",
                control: "location_city.control_characters",
            },
            &mut issues,
        )
        .map(Some),
    };

    let postal_code = match (country, input.location_postal_code.as_deref()) {
        // An unknown country is reported on its own field: there is no pack to read the code in.
        (_, None) | (None, _) => Some(None),
        (Some(country), Some(code)) => {
            let code = CountryPackRegistry::normalize_postal_code(country, code);
            if code.is_none() {
                issues.push(issue(
                    "/location_postal_code",
                    "postal_code.invalid",
                    "Enter a postal code of the job's country.",
                ));
            }
            code.map(Some)
        }
    };

    let department = match input.department.as_deref() {
        None => Some(None),
        Some(department) => line(
            department,
            MAX_DEPARTMENT_CHARS,
            LineCodes {
                pointer: "/department".to_owned(),
                length: "department.invalid_length",
                length_message: "Enter 1 to 80 characters.",
                control: "department.control_characters",
            },
            &mut issues,
        )
        .map(Some),
    };

    let currency = Currency::parse(&input.currency);
    if currency.is_none() {
        issues.push(issue(
            "/currency",
            "currency.unknown",
            "Choose an ISO 4217 currency code.",
        ));
    }
    let salary = validate_salary(
        input.salary_min,
        input.salary_max,
        input.salary_period,
        &mut issues,
    );

    check_text(
        &input.description,
        MAX_DESCRIPTION_CHARS,
        "/description",
        ("description.too_long", "Enter at most 20,000 characters."),
        "description.control_characters",
        &mut issues,
    );

    // The criteria an attribute may name: only those that already have an ID.
    let criterion_ids: BTreeSet<Uuid> = input.criteria.iter().filter_map(|c| c.id).collect();
    let requirements = validate_criteria(input.criteria, &mut issues);
    let knockout_questions = validate_questions(input.knockout_questions, &mut issues);
    let scorecard_template =
        validate_attributes(input.scorecard_attributes, &criterion_ids, &mut issues);

    let autopilot_mode = AutopilotMode::parse(&input.autopilot_mode);
    if autopilot_mode.is_none() {
        issues.push(issue(
            "/autopilot_mode",
            "autopilot_mode.unavailable",
            "Only off is available.",
        ));
    }

    let valid_through = match input.valid_through.as_deref() {
        None => None,
        Some(value) => {
            let parsed = parse_valid_through(value);
            if parsed.is_none() {
                issues.push(valid_through_issue());
            }
            parsed
        }
    };

    match (
        title,
        country,
        city,
        postal_code,
        department,
        currency,
        autopilot_mode,
    ) {
        (
            Some(title),
            Some(country),
            Some(city),
            Some(postal_code),
            Some(department),
            Some(currency),
            Some(autopilot_mode),
        ) if issues.is_empty() => Ok(JobContent {
            title,
            language: input.language,
            contract_type: input.contract_type,
            workplace_type: input.workplace_type,
            location: Location {
                country,
                subdivision: input.location_subdivision_code,
                city,
                postal_code,
            },
            currency,
            salary,
            description: input.description,
            department,
            requirements,
            knockout_questions,
            scorecard_template,
            autopilot_mode,
            valid_through,
        }),
        _ => Err(issues),
    }
}

/// Spec §5.1: both bounds or neither, `0 ≤ min ≤ max ≤ 10^11`, and a period exactly when the
/// salary is set. Each problem has its own code.
fn validate_salary(
    min: Option<i64>,
    max: Option<i64>,
    period: Option<SalaryPeriod>,
    issues: &mut Vec<JobIssue>,
) -> Option<Salary> {
    let in_range = |value: i64| (0..=MAX_SALARY_MINOR_UNITS).contains(&value);
    for (pointer, value) in [("/salary_min_cents", min), ("/salary_max_cents", max)] {
        if value.is_some_and(|value| !in_range(value)) {
            issues.push(issue(
                pointer,
                "salary.out_of_range",
                "Enter an amount from 0 to 100,000,000,000 minor units.",
            ));
        }
    }
    match (min, max, period) {
        (None, None, None) => None,
        (None, None, Some(_)) => {
            issues.push(issue(
                "/salary_period",
                "salary_period.without_salary",
                "Remove the period, or enter a salary range.",
            ));
            None
        }
        (Some(_), None, _) | (None, Some(_), _) => {
            let pointer = if min.is_none() {
                "/salary_min_cents"
            } else {
                "/salary_max_cents"
            };
            issues.push(issue(
                pointer,
                "salary.incomplete",
                "Enter both the minimum and the maximum, or neither.",
            ));
            None
        }
        (Some(min), Some(max), period) => {
            if in_range(min) && in_range(max) && min > max {
                issues.push(issue(
                    "/salary_min_cents",
                    "salary.min_above_max",
                    "The minimum must not be above the maximum.",
                ));
            }
            let Some(period) = period else {
                issues.push(issue(
                    "/salary_period",
                    "salary_period.required",
                    "Choose the period the salary is for.",
                ));
                return None;
            };
            Some(Salary {
                min_minor_units: min,
                max_minor_units: max,
                period,
            })
        }
    }
}

/// Reports a repeated ID at `{prefix}/{index}/id`.
fn check_unique_ids(
    ids: impl Iterator<Item = Option<Uuid>>,
    prefix: &str,
    code: &'static str,
    issues: &mut Vec<JobIssue>,
) {
    let mut seen = BTreeSet::new();
    for (index, id) in ids.enumerate() {
        if let Some(id) = id
            && !seen.insert(id)
        {
            issues.push(issue(
                format!("{prefix}/{index}/id"),
                code,
                "This ID is used twice.",
            ));
        }
    }
}

/// Spec §5.3: 0 to 20 criteria in a draft, each with a name, a description, and a weight from 1
/// to 100; when there are any, the weights sum to exactly 100. The weights are never changed.
fn validate_criteria(input: Vec<CriterionInput>, issues: &mut Vec<JobIssue>) -> Requirements {
    const PREFIX: &str = "/requirements_json/criteria";
    if input.len() > MAX_CRITERIA {
        issues.push(issue(
            PREFIX,
            "requirements.too_many",
            "A job has at most 20 criteria.",
        ));
    }
    check_unique_ids(
        input.iter().map(|c| c.id),
        PREFIX,
        "criterion.duplicate_id",
        issues,
    );
    // Any `i64` may arrive: a sum that overflows is not 100 either.
    let sum = input
        .iter()
        .try_fold(0i64, |sum, criterion| sum.checked_add(criterion.weight));
    if !input.is_empty() && sum != Some(100) {
        issues.push(issue(
            PREFIX,
            "requirements.weights_sum",
            "The weights of the criteria must sum to exactly 100.",
        ));
    }
    let mut criteria = Vec::with_capacity(input.len());
    for (index, criterion) in input.into_iter().enumerate() {
        let name = line(
            &criterion.name,
            MAX_NAME_CHARS,
            LineCodes {
                pointer: format!("{PREFIX}/{index}/name"),
                length: "criterion.name_invalid_length",
                length_message: "Enter 1 to 120 characters.",
                control: "criterion.name_control_characters",
            },
            issues,
        );
        check_text(
            &criterion.description,
            MAX_ITEM_DESCRIPTION_CHARS,
            format!("{PREFIX}/{index}/description"),
            (
                "criterion.description_too_long",
                "Enter at most 500 characters.",
            ),
            "criterion.description_control_characters",
            issues,
        );
        let weight = u8::try_from(criterion.weight)
            .ok()
            .filter(|weight| (1..=100).contains(weight));
        if weight.is_none() {
            issues.push(issue(
                format!("{PREFIX}/{index}/weight"),
                "criterion.weight_out_of_range",
                "Enter a whole number from 1 to 100.",
            ));
        }
        if let (Some(name), Some(weight)) = (name, weight) {
            criteria.push(Criterion {
                id: criterion.id.unwrap_or_else(Uuid::new_v4),
                name,
                description: criterion.description,
                weight,
                must_have: criterion.must_have,
            });
        }
    }
    Requirements { criteria }
}

/// Spec §5.1: at most 10 knockout questions of 1 to 300 characters.
fn validate_questions(
    input: Vec<KnockoutQuestionInput>,
    issues: &mut Vec<JobIssue>,
) -> Vec<KnockoutQuestion> {
    const PREFIX: &str = "/knockout_questions";
    if input.len() > MAX_KNOCKOUT_QUESTIONS {
        issues.push(issue(
            PREFIX,
            "knockout_questions.too_many",
            "A job has at most 10 knockout questions.",
        ));
    }
    check_unique_ids(
        input.iter().map(|q| q.id),
        PREFIX,
        "knockout_question.duplicate_id",
        issues,
    );
    let mut questions = Vec::with_capacity(input.len());
    for (index, question) in input.into_iter().enumerate() {
        let text = line(
            &question.question,
            MAX_QUESTION_CHARS,
            LineCodes {
                pointer: format!("{PREFIX}/{index}/question"),
                length: "knockout_question.invalid_length",
                length_message: "Enter 1 to 300 characters.",
                control: "knockout_question.control_characters",
            },
            issues,
        );
        if let Some(text) = text {
            questions.push(KnockoutQuestion {
                id: question.id.unwrap_or_else(Uuid::new_v4),
                question: text,
                disqualifying_answer: question.disqualifying_answer,
            });
        }
    }
    questions
}

/// Spec §5.1: at most 20 attributes, each with a name, a description, and an optional criterion
/// of the same job.
pub(crate) fn validate_attributes(
    input: Vec<AttributeInput>,
    criteria: &BTreeSet<Uuid>,
    issues: &mut Vec<JobIssue>,
) -> ScorecardTemplate {
    const PREFIX: &str = "/scorecard_template/attributes";
    if input.len() > MAX_SCORECARD_ATTRIBUTES {
        issues.push(issue(
            PREFIX,
            "scorecard.too_many",
            "A scorecard has at most 20 attributes.",
        ));
    }
    check_unique_ids(
        input.iter().map(|a| a.id),
        PREFIX,
        "scorecard_attribute.duplicate_id",
        issues,
    );
    let mut attributes = Vec::with_capacity(input.len());
    for (index, attribute) in input.into_iter().enumerate() {
        let name = line(
            &attribute.name,
            MAX_NAME_CHARS,
            LineCodes {
                pointer: format!("{PREFIX}/{index}/name"),
                length: "scorecard_attribute.name_invalid_length",
                length_message: "Enter 1 to 120 characters.",
                control: "scorecard_attribute.name_control_characters",
            },
            issues,
        );
        check_text(
            &attribute.description,
            MAX_ITEM_DESCRIPTION_CHARS,
            format!("{PREFIX}/{index}/description"),
            (
                "scorecard_attribute.description_too_long",
                "Enter at most 500 characters.",
            ),
            "scorecard_attribute.description_control_characters",
            issues,
        );
        if attribute
            .criterion_id
            .is_some_and(|id| !criteria.contains(&id))
        {
            issues.push(issue(
                format!("{PREFIX}/{index}/criterion_id"),
                "scorecard_attribute.unknown_criterion",
                "Choose one of this job's criteria, or none.",
            ));
        }
        if let Some(name) = name {
            attributes.push(ScorecardAttribute {
                id: attribute.id.unwrap_or_else(Uuid::new_v4),
                name,
                description: attribute.description,
                criterion_id: attribute.criterion_id,
            });
        }
    }
    ScorecardTemplate { attributes }
}

/// An opening as a request gives it: an existing opening of the job by its ID, or a new one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpeningInput {
    pub id: Option<JobOpeningId>,
    /// `YYYY-MM-DD`.
    pub target_start_date: Option<String>,
}

/// An opening the job has now, as a replacement sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CurrentOpening {
    pub id: JobOpeningId,
    pub status: OpeningStatus,
}

/// What a replacement of a job's openings does (spec §7.1).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpeningsPlan {
    /// Existing openings that stay, with their new target start date.
    pub keep: Vec<(JobOpeningId, Option<Date>)>,
    /// New `open` openings, with their target start date.
    pub add: Vec<Option<Date>>,
    /// Existing openings that are removed. Never a `filled` one.
    pub remove: Vec<JobOpeningId>,
}

/// Plans the replacement of a job's openings by `requested`, the job's whole set of openings
/// after the change (spec §5.2, §7.1): 1 to 100 entries; an `id` names one of the job's openings,
/// once; an entry without one adds an `open` opening; an opening not listed is removed, and a
/// `filled` opening is never removed. `pointer` is where the list sits in the request (`""` for
/// a body that is the list).
pub fn plan_openings(
    current: &[CurrentOpening],
    requested: Vec<OpeningInput>,
    pointer: &str,
) -> Result<OpeningsPlan, Vec<JobIssue>> {
    let mut issues = Vec::new();
    if !(MIN_OPENINGS..=MAX_OPENINGS).contains(&requested.len()) {
        issues.push(issue(
            pointer,
            "openings.count",
            "A job has 1 to 100 openings.",
        ));
    }
    let mut plan = OpeningsPlan::default();
    let mut listed = BTreeSet::new();
    for (index, opening) in requested.into_iter().enumerate() {
        let date = match opening.target_start_date.as_deref() {
            None => Some(None),
            Some(text) => parse_date(text).map(Some),
        };
        if date.is_none() {
            issues.push(issue(
                format!("{pointer}/{index}/target_start_date"),
                "opening.target_start_date_invalid",
                "Enter a date as YYYY-MM-DD.",
            ));
        }
        match opening.id {
            None => plan.add.push(date.flatten()),
            Some(id) if !current.iter().any(|o| o.id == id) => issues.push(issue(
                format!("{pointer}/{index}/id"),
                "opening.unknown_id",
                "This is not an opening of the job.",
            )),
            Some(id) if !listed.insert(id) => issues.push(issue(
                format!("{pointer}/{index}/id"),
                "opening.duplicate_id",
                "This opening is listed twice.",
            )),
            Some(id) => plan.keep.push((id, date.flatten())),
        }
    }
    for opening in current {
        if listed.contains(&opening.id) {
            continue;
        }
        if opening.status == OpeningStatus::Filled {
            issues.push(issue(
                pointer,
                "openings.filled_removed",
                "A filled opening is never removed; list it.",
            ));
        } else {
            plan.remove.push(opening.id);
        }
    }
    if issues.is_empty() {
        Ok(plan)
    } else {
        Err(issues)
    }
}

/// A calendar date written exactly `YYYY-MM-DD`, in the years 1 to 9999 that a Postgres `date`
/// takes and prints with four digits.
pub fn parse_date(text: &str) -> Option<Date> {
    let date: Date = text.parse().ok()?;
    ((1..=9999).contains(&date.year()) && date.to_string() == text).then_some(date)
}

/// The position after which the next page of a unit's job list starts. The list runs from the
/// newest job to the oldest, by creation time and then ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListCursor {
    pub created_at: Timestamp,
    pub id: JobId,
}

impl ListCursor {
    /// The opaque text a client passes back: URL-safe Base64 of the position.
    pub fn encode(self) -> String {
        URL_SAFE_NO_PAD.encode(format!(
            "{}:{}",
            self.created_at.as_microsecond(),
            self.id.as_uuid()
        ))
    }

    /// The cursor `text` names, or `None` when it is not one [`ListCursor::encode`] wrote.
    pub fn decode(text: &str) -> Option<Self> {
        let bytes = URL_SAFE_NO_PAD.decode(text).ok()?;
        let text = std::str::from_utf8(&bytes).ok()?;
        let (micros, id) = text.split_once(':')?;
        let created_at = Timestamp::from_microsecond(micros.parse().ok()?).ok()?;
        let id = Uuid::try_parse(id).ok()?;
        Some(Self {
            created_at,
            id: JobId::from_uuid(id),
        })
    }
}

#[cfg(test)]
mod tests;
