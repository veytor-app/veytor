//! Jobs (requisitions) and their openings (job requisitions spec §5.1 to §5.3, §7.1): the closed
//! sets of values a job has, the typed contents of its JSON columns, the validation of a job's
//! content and of a replacement of its openings, weight normalization, and the cursor of the job
//! list.
//!
//! No country rule lives here: contract types, subdivisions, and currencies come from the
//! [`CountryPackRegistry`] and its committed tables (REL-06).
//!
//! A job's texts (title, description, criteria, questions, scorecard) are staff free text: the
//! types that carry them never show them in their `Debug` output, so neither a log line nor a
//! panic message can (spec §4).

pub mod architect;
pub mod distribution;
pub mod drafts;
pub mod feed;
pub mod guardrail;
pub mod indexing;
pub mod public;
#[cfg(feature = "test-support")]
pub mod testing;
pub mod weights;
pub mod workflow;

pub use weights::normalize_weights;
pub use workflow::openings;

use std::fmt;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::country_packs::{CountryCode, Currency};

macro_rules! closed_set {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident = $text:literal,)* }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        pub enum $name {
            $($(#[$vmeta])* #[serde(rename = $text)] $variant,)*
        }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant,)*];

            /// The stored and serialized name.
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)*
                }
            }

            /// The value named `value` exactly, or `None`.
            pub fn parse(value: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|v| v.as_str() == value)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

closed_set! {
    /// A job's status (spec §7.4, §7.5). A new job is a `Draft`.
    JobStatus {
        Draft = "draft",
        PendingApproval = "pending_approval",
        Open = "open",
        Closed = "closed",
        Filled = "filled",
    }
}

closed_set! {
    /// How a submission of a job for approval ended (spec §5.4). A pending one has none.
    ApprovalDecision {
        Approved = "approved",
        Rejected = "rejected",
        Withdrawn = "withdrawn",
    }
}

closed_set! {
    /// An opening's status (spec §5.2). A new opening is `Open`.
    OpeningStatus {
        Open = "open",
        Filled = "filled",
        Cancelled = "cancelled",
    }
}

closed_set! {
    /// The language of a job's content (spec §5.1, Q2).
    JobLanguage {
        EnUs = "en-US",
        PtBr = "pt-BR",
    }
}

closed_set! {
    /// Where the work happens.
    WorkplaceType {
        Onsite = "onsite",
        Hybrid = "hybrid",
        Remote = "remote",
    }
}

closed_set! {
    /// The period a salary is stated for.
    SalaryPeriod {
        Year = "year",
        Month = "month",
        Week = "week",
        Day = "day",
        Hour = "hour",
    }
}

closed_set! {
    /// The answer to a knockout question that does not meet its requirement.
    DisqualifyingAnswer {
        Yes = "yes",
        No = "no",
    }
}

closed_set! {
    /// What autopilot may do on the job. Only `off` exists until ATS-013 adds its modes.
    AutopilotMode {
        Off = "off",
    }
}

/// Whether a job accepts applications: exactly when it is `open` (spec §7.6, ADR 0005 §1).
/// Every path that accepts an application calls it on a status read under the job row's
/// `FOR SHARE` lock, in the transaction that stores the application.
pub fn accepts_applications(job: &crate::repo::jobs::Job) -> bool {
    job.status == JobStatus::Open
}

/// The longest title, in characters, after trimming.
pub const MAX_TITLE_CHARS: usize = 200;
/// The longest city, in characters, after trimming.
pub const MAX_CITY_CHARS: usize = 120;
/// The longest department, in characters, after trimming.
pub const MAX_DEPARTMENT_CHARS: usize = 80;
/// The longest description, in characters.
pub const MAX_DESCRIPTION_CHARS: usize = 20_000;
/// The most criteria a job has.
pub const MAX_CRITERIA: usize = weights::MAX_WEIGHTS;
/// The longest criterion or scorecard attribute name, in characters, after trimming.
pub const MAX_NAME_CHARS: usize = 120;
/// The longest criterion or scorecard attribute description, in characters.
pub const MAX_ITEM_DESCRIPTION_CHARS: usize = 500;
/// The most knockout questions a job has.
pub const MAX_KNOCKOUT_QUESTIONS: usize = 10;
/// The longest knockout question, in characters, after trimming.
pub const MAX_QUESTION_CHARS: usize = 300;
/// The most scorecard attributes a job has.
pub const MAX_SCORECARD_ATTRIBUTES: usize = 20;
/// The largest salary bound, in minor units.
pub const MAX_SALARY_MINOR_UNITS: i64 = 100_000_000_000;
/// The fewest and the most openings a job has.
pub const MIN_OPENINGS: usize = 1;
pub const MAX_OPENINGS: usize = 100;

/// The `requirements_json` column: the job's weighted criteria.
// Stored JSON: every optional member has a default, so rows written by a newer build still
// read (REL-02).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Requirements {
    #[serde(default)]
    pub criteria: Vec<Criterion>,
}

/// A weighted requirement of a job (spec §5.3).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Criterion {
    pub id: Uuid,
    /// 1 to 120 characters, trimmed.
    pub name: String,
    /// At most 500 characters.
    #[serde(default)]
    pub description: String,
    /// 1 to 100; the weights of a job's criteria sum to 100.
    pub weight: u8,
    #[serde(default)]
    pub must_have: bool,
}

/// One entry of the `knockout_questions` column.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnockoutQuestion {
    pub id: Uuid,
    /// 1 to 300 characters, trimmed.
    pub question: String,
    pub disqualifying_answer: DisqualifyingAnswer,
}

/// The `scorecard_template` column: the attributes interviewers rate.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScorecardTemplate {
    #[serde(default)]
    pub attributes: Vec<ScorecardAttribute>,
}

/// One attribute of a scorecard template.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ScorecardAttribute {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    /// 1 to 120 characters, trimmed.
    pub name: String,
    /// At most 500 characters.
    #[serde(default)]
    pub description: String,
    /// The criterion of the same job it rates, if any.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "uuid", required = true)]
    pub criterion_id: Option<Uuid>,
}

/// A salary range in minor units of the job's currency (spec §4): `0 ≤ min ≤ max ≤ 10^11`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Salary {
    pub min_minor_units: i64,
    pub max_minor_units: i64,
    pub period: SalaryPeriod,
}

/// Where the person will work.
#[derive(Clone, PartialEq, Eq)]
pub struct Location {
    /// The country of employment: it selects the job's Country Pack.
    pub country: CountryCode,
    /// An ISO 3166-2 code of a subdivision of `country`, from its pack's list.
    pub subdivision: Option<String>,
    /// 1 to 120 characters, trimmed.
    pub city: Option<String>,
    /// Normalized by the pack of `country`.
    pub postal_code: Option<String>,
}

/// A job's validated content: every field of spec §5.1 but the IDs, the status, and the
/// timestamps. It only changes while the job is a draft.
#[derive(Clone, PartialEq, Eq)]
pub struct JobContent {
    /// 1 to 200 characters, trimmed.
    pub title: String,
    pub language: JobLanguage,
    /// A contract type ID of the pack of the location's country.
    pub contract_type: Option<String>,
    pub workplace_type: WorkplaceType,
    pub location: Location,
    pub currency: Currency,
    pub salary: Option<Salary>,
    /// Plain text, at most 20,000 characters. Never rendered as HTML.
    pub description: String,
    /// 1 to 80 characters, trimmed (career site spec §5.2).
    pub department: Option<String>,
    pub requirements: Requirements,
    pub knockout_questions: Vec<KnockoutQuestion>,
    pub scorecard_template: ScorecardTemplate,
    pub autopilot_mode: AutopilotMode,
    /// Until when the posting is offered to search engines; it never closes the job. While the
    /// job is open this alone changes, on its own route.
    pub valid_through: Option<Timestamp>,
}

impl fmt::Debug for JobContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Staff free text never appears: only closed values and counts.
        f.debug_struct("JobContent")
            .field("language", &self.language)
            .field("contract_type", &self.contract_type)
            .field("workplace_type", &self.workplace_type)
            .field("country", &self.location.country)
            .field("subdivision", &self.location.subdivision)
            .field("currency", &self.currency)
            .field("salary", &self.salary)
            .field("criteria", &self.requirements.criteria.len())
            .field("knockout_questions", &self.knockout_questions.len())
            .field(
                "scorecard_attributes",
                &self.scorecard_template.attributes.len(),
            )
            .field("autopilot_mode", &self.autopilot_mode)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_sets_parse_back_their_names() {
        for status in JobStatus::ALL {
            assert_eq!(JobStatus::parse(status.as_str()), Some(*status));
            assert_eq!(
                serde_json::to_value(status).unwrap(),
                serde_json::json!(status.as_str())
            );
        }
        assert_eq!(
            JobStatus::ALL
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>(),
            ["draft", "pending_approval", "open", "closed", "filled"]
        );
        assert_eq!(
            OpeningStatus::parse("cancelled"),
            Some(OpeningStatus::Cancelled)
        );
        assert_eq!(JobLanguage::parse("pt-BR"), Some(JobLanguage::PtBr));
        assert_eq!(JobLanguage::parse("pt-br"), None);
        assert_eq!(AutopilotMode::ALL, [AutopilotMode::Off]);
        assert_eq!(SalaryPeriod::ALL.len(), 5);
    }

    #[test]
    fn only_an_open_job_accepts_applications() {
        let content = drafts::validate(drafts::ContentInput::new(
            "Engineer".to_owned(),
            CountryCode::parse("BR").unwrap(),
            Currency::parse("BRL").unwrap(),
        ))
        .unwrap();
        let now = jiff::Timestamp::UNIX_EPOCH;
        for status in JobStatus::ALL {
            let job = crate::repo::jobs::Job {
                id: crate::ids::JobId::new(),
                business_unit_id: crate::ids::BusinessUnitId::new(),
                status: *status,
                content: content.clone(),
                created_by: crate::repo::candidates::CreatedBy::User(crate::ids::UserId::new()),
                created_at: now,
                updated_at: now,
                opened_at: None,
                closed_at: None,
                filled_at: None,
            };
            assert_eq!(
                accepts_applications(&job),
                *status == JobStatus::Open,
                "{status}"
            );
        }
    }

    #[test]
    fn content_never_shows_its_texts_in_debug_output() {
        let content = drafts::ContentInput::new(
            "Secret title".to_owned(),
            CountryCode::parse("BR").unwrap(),
            Currency::parse("BRL").unwrap(),
        );
        let mut content = drafts::validate(content).unwrap();
        content.description = "Secret description".to_owned();
        let shown = format!("{content:?}");
        assert!(!shown.contains("Secret"), "{shown}");
    }
}
