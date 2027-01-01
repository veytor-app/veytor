//! Job drafts (job requisitions spec §7.1): create, list, read, and edit the jobs of one business
//! unit, and replace a draft's openings. A job is created as a `draft`; its content and openings
//! change only while it is one (`409 job-state-conflict` otherwise). Submission, approval, and
//! the other transitions are in [`crate::routes::job_workflow`].
//!
//! Every route runs under `/v1/business-units/{business_unit_id}/jobs/…` through
//! [`BusinessUnitScope`]: a unit of another organization is `404`, a unit the caller may not read
//! is `403`. A job addressed by its ID is then looked up in that unit (`404` when it is not there,
//! also for a job of another unit or organization) before the permission is checked (`403`), so
//! another organization's job is indistinguishable from one that does not exist.
//!
//! Job content is staff free text: it never appears in logs, Problem Details, or `audit_logs`
//! details (spec §4). Request and response types leave it out of their `Debug` output.

use std::collections::BTreeMap;
use std::fmt;

use ats_core::auth::permissions::Permissions;
use ats_core::auth::permissions::UnitPermission;
use ats_core::country_packs::{CountryCode, Currency};
use ats_core::country_packs::{RuleCategory, Severity};
use ats_core::fit::score::criteria_digest;
use ats_core::ids::{JobId, JobOpeningId};
use ats_core::jobs::drafts::{
    self, AttributeInput, ContentInput, CriterionInput, JobIssue, KnockoutQuestionInput,
    ListCursor, OpeningInput,
};
use ats_core::jobs::guardrail::{ComplianceReport, Finding, JobGuardrail};
use ats_core::jobs::indexing::IndexingAction;
use ats_core::jobs::{
    ApprovalDecision, DisqualifyingAnswer, JobContent, JobLanguage, JobStatus, OpeningStatus,
    SalaryPeriod, WorkplaceType,
};
use ats_core::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use ats_core::repo;
use ats_core::repo::candidates::CreatedBy;
use ats_core::repo::job_workflow::JobApproval;
use ats_core::repo::jobs::{Job, Opening};
use ats_core::tenancy::TenantTx;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::{Deserialize, Deserializer, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{AuthContext, BusinessUnitScope};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::assessments::DiscVectorBody;
use crate::routes::auth::trace_id;
use crate::routes::fit;

/// The default and the largest page of the list.
pub const DEFAULT_LIMIT: u32 = 50;
pub const MAX_LIMIT: u32 = 100;

/// An API name for a closed set of `ats-core`, with conversions both ways.
macro_rules! api_enum {
    ($(#[$meta:meta])* $name:ident <=> $core:ident { $($variant:ident = $text:tt,)* }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
        pub enum $name {
            $(#[serde(rename = $text)] $variant,)*
        }

        impl $name {
            /// Every value, in the order of the type.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)*];
        }

        impl From<$core> for $name {
            fn from(value: $core) -> Self {
                match value {
                    $($core::$variant => Self::$variant,)*
                }
            }
        }

        impl From<$name> for $core {
            fn from(value: $name) -> Self {
                match value {
                    $($name::$variant => Self::$variant,)*
                }
            }
        }
    };
}

api_enum! {
    /// A job's status: `draft` until it is submitted for approval.
    JobStatusName <=> JobStatus {
        Draft = "draft",
        PendingApproval = "pending_approval",
        Open = "open",
        Closed = "closed",
        Filled = "filled",
    }
}

api_enum! {
    /// How a submission ended: `approved`, `rejected`, or `withdrawn`.
    ApprovalDecisionName <=> ApprovalDecision {
        Approved = "approved",
        Rejected = "rejected",
        Withdrawn = "withdrawn",
    }
}

api_enum! {
    /// An opening's status.
    OpeningStatusName <=> OpeningStatus {
        Open = "open",
        Filled = "filled",
        Cancelled = "cancelled",
    }
}

api_enum! {
    /// The language of the job's content.
    JobLanguageName <=> JobLanguage {
        EnUs = "en-US",
        PtBr = "pt-BR",
    }
}

api_enum! {
    /// Where the work happens.
    WorkplaceTypeName <=> WorkplaceType {
        Onsite = "onsite",
        Hybrid = "hybrid",
        Remote = "remote",
    }
}

api_enum! {
    /// The period a salary is stated for.
    SalaryPeriodName <=> SalaryPeriod {
        Year = "year",
        Month = "month",
        Week = "week",
        Day = "day",
        Hour = "hour",
    }
}

api_enum! {
    /// The answer to a knockout question that does not meet the requirement.
    DisqualifyingAnswerName <=> DisqualifyingAnswer {
        Yes = "yes",
        No = "no",
    }
}

/// Who created a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
pub enum PrincipalKind {
    #[serde(rename = "user")]
    User,
    #[serde(rename = "api_key")]
    ApiKey,
}

/// The principal that created a job.
#[derive(Debug, Serialize, ToSchema)]
pub struct CreatedByBody {
    pub kind: PrincipalKind,
    /// The user's or the API key's ID.
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
}

/// Where the person will work.
#[derive(Debug, Serialize, ToSchema)]
pub struct LocationBody {
    /// ISO 3166-1 alpha-2: the country of employment, which selects the job's Country Pack.
    pub country_code: String,
    /// ISO 3166-2, such as `US-CO`.
    pub subdivision_code: Option<String>,
    // A city is staff free text, but not personal data; it is shown as given.
    pub city: Option<String>,
}

/// Where the person will work, as staff read it: with the postal code distances are measured to.
#[derive(Debug, Serialize, ToSchema)]
pub struct JobLocationBody {
    #[serde(flatten)]
    pub place: LocationBody,
    /// In the form of the country's pack; `null` when not given.
    pub postal_code: Option<String>,
}

/// A salary range in minor units of `currency` (cents for USD, EUR, and BRL; whole yen for
/// JPY).
#[derive(Debug, Serialize, ToSchema)]
pub struct SalaryBody {
    pub min_cents: i64,
    /// Equal to `min_cents` for a fixed pay.
    pub max_cents: i64,
    /// ISO 4217, such as `BRL`.
    pub currency: String,
    pub period: SalaryPeriodName,
}

/// A weighted criterion.
#[derive(Serialize, ToSchema)]
pub struct CriterionBody {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub name: String,
    pub description: String,
    /// 1 to 100; the weights of a job's criteria sum to 100.
    pub weight: u8,
    pub must_have: bool,
}

/// The job's weighted criteria.
#[derive(Serialize, ToSchema)]
pub struct RequirementsBody {
    pub criteria: Vec<CriterionBody>,
}

/// A yes-or-no question asked when a candidate applies.
#[derive(Serialize, ToSchema)]
pub struct KnockoutQuestionBody {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub question: String,
    pub disqualifying_answer: DisqualifyingAnswerName,
}

/// An attribute interviewers rate.
#[derive(Serialize, ToSchema)]
pub struct ScorecardAttributeBody {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub name: String,
    pub description: String,
    /// The criterion of this job the attribute rates, if any.
    #[schema(value_type = Option<String>, format = "uuid")]
    pub criterion_id: Option<Uuid>,
}

/// The attributes interviewers rate.
#[derive(Serialize, ToSchema)]
pub struct ScorecardTemplateBody {
    pub attributes: Vec<ScorecardAttributeBody>,
}

/// One opening (head) of a job.
#[derive(Debug, Serialize, ToSchema)]
pub struct OpeningBody {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub status: OpeningStatusName,
    /// `YYYY-MM-DD`.
    #[schema(format = "date")]
    pub target_start_date: Option<String>,
    #[schema(format = "date-time")]
    pub filled_at: Option<String>,
    #[schema(format = "date-time")]
    pub cancelled_at: Option<String>,
}

/// How many openings the job has, by status.
#[derive(Debug, Serialize, ToSchema)]
pub struct HeadcountBody {
    /// Every opening, whatever its status.
    pub total: u32,
    pub open: u32,
    pub filled: u32,
    pub cancelled: u32,
}

/// The approval the job waits for.
#[derive(Debug, Serialize, ToSchema)]
pub struct PendingApprovalBody {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub submitted_by: CreatedByBody,
    #[schema(format = "date-time")]
    pub submitted_at: String,
}

api_enum! {
    /// How serious a finding is: `block` stops submission and approval; `warn` is shown to the
    /// approver.
    SeverityName <=> Severity {
        Block = "block",
        Warn = "warn",
    }
}

api_enum! {
    /// What a guardrail rule protects.
    RuleCategoryName <=> RuleCategory {
        Age = "age",
        SexOrGender = "sex_or_gender",
        PregnancyOrFamily = "pregnancy_or_family",
        MaritalStatus = "marital_status",
        RaceOrColor = "race_or_color",
        NationalOriginOrCitizenship = "national_origin_or_citizenship",
        Religion = "religion",
        Disability = "disability",
        SexualOrientation = "sexual_orientation",
        Appearance = "appearance",
        Pay = "pay",
        Location = "location",
    }
}

/// One rule of the legal guardrail that the job breaks.
// `Debug` leaves the excerpt, staff free text, out (spec §4).
#[derive(Serialize, Deserialize, ToSchema)]
pub struct FindingBody {
    /// Stable, such as `us.citizenship.requirement`.
    pub rule_id: String,
    pub severity: SeverityName,
    pub category: RuleCategoryName,
    /// `compliance.<rule_id>`: the code a `job-not-ready` problem names for this finding.
    pub code: String,
    /// The law the rule follows, such as `ADEA, 29 U.S.C. § 623(e)`.
    pub legal_reference: String,
    /// The JSON pointer of the field, such as `/requirements_json/criteria/2/name`. Pay findings
    /// name `/salary_min_cents`, location findings `/location_subdivision_code`.
    pub pointer: String,
    /// UTF-16 code unit offset of the match in the field. Absent for pay and location findings.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub start: Option<u32>,
    /// UTF-16 code unit offset just past the match. Absent for pay and location findings.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub end: Option<u32>,
    /// The matched text of the field. Absent for pay and location findings.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub excerpt: Option<String>,
}

impl fmt::Debug for FindingBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FindingBody")
            .field("rule_id", &self.rule_id)
            .field("severity", &self.severity)
            .field("pointer", &self.pointer)
            .field("start", &self.start)
            .field("end", &self.end)
            .finish_non_exhaustive()
    }
}

/// The legal guardrail's findings on the job's current content, computed on every read with the
/// rules of the running build.
#[derive(Debug, Serialize, ToSchema)]
pub struct ComplianceBody {
    /// The guardrail rule set the findings come from, such as `jr1-0123456789abcdef`.
    pub rules_version: String,
    /// Whether any finding is `block`.
    pub blocking: bool,
    /// In field order (title, description, criteria, knockout questions, city, then location
    /// and pay), then by `start`, then by rule ID.
    pub findings: Vec<FindingBody>,
}

impl From<ComplianceReport> for ComplianceBody {
    fn from(report: ComplianceReport) -> Self {
        Self {
            rules_version: report.rules_version,
            blocking: report.blocking,
            findings: report.findings.into_iter().map(finding_body).collect(),
        }
    }
}

pub(crate) fn finding_body(finding: Finding) -> FindingBody {
    let offset = |value: usize| u32::try_from(value).unwrap_or(u32::MAX);
    let code = finding.code();
    let (start, end, excerpt) = match finding.text {
        Some(text) => (
            Some(offset(text.start)),
            Some(offset(text.end)),
            Some(text.excerpt),
        ),
        None => (None, None, None),
    };
    FindingBody {
        rule_id: finding.rule_id.to_owned(),
        severity: finding.severity.into(),
        category: finding.category.into(),
        code,
        legal_reference: finding.legal_reference.to_owned(),
        pointer: finding.pointer,
        start,
        end,
        excerpt,
    }
}

/// A job.
// `Debug` leaves the staff free text out (spec §4). These notes are plain comments so the
// OpenAPI description stays as it is.
#[derive(Serialize, ToSchema)]
pub struct JobBody {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub business_unit_id: Uuid,
    pub status: JobStatusName,
    pub title: String,
    pub language: JobLanguageName,
    /// A contract type ID of the location country's pack (`GET
    /// /v1/countries/{country_code}/job-profile`).
    pub contract_type: Option<String>,
    pub workplace_type: WorkplaceTypeName,
    pub location: JobLocationBody,
    /// `null` when no salary is stated.
    pub salary: Option<SalaryBody>,
    /// Plain text: blank lines separate paragraphs, and lines starting with `- ` are list items.
    /// Never HTML.
    pub description: String,
    pub department: Option<String>,
    pub requirements_json: RequirementsBody,
    pub knockout_questions: Vec<KnockoutQuestionBody>,
    pub scorecard_template: ScorecardTemplateBody,
    /// `off`: autopilot takes no action on this job.
    pub autopilot_mode: String,
    /// Until when the posting is offered to search engines, or `null`.
    #[schema(required = true, format = "date-time")]
    pub valid_through: Option<String>,
    /// In creation order.
    pub openings: Vec<OpeningBody>,
    pub headcount: HeadcountBody,
    /// The approval the job waits for while `pending_approval`; otherwise `null`.
    pub pending_approval: Option<PendingApprovalBody>,
    pub created_by: CreatedByBody,
    #[schema(format = "date-time")]
    pub created_at: String,
    #[schema(format = "date-time")]
    pub updated_at: String,
    /// The latest approval.
    #[schema(format = "date-time")]
    pub opened_at: Option<String>,
    #[schema(format = "date-time")]
    pub closed_at: Option<String>,
    #[schema(format = "date-time")]
    pub filled_at: Option<String>,
    /// The legal guardrail's findings on the current content (`GET
    /// /v1/countries/{country_code}/job-profile` names the rule set).
    pub compliance: ComplianceBody,
    /// The DISC profile the hiring team set for the job (`PUT
    /// …/jobs/{job_id}/ideal-disc-profile`), or `null`: none is set, or the caller lacks
    /// `assessments.read`.
    #[schema(required = true)]
    pub ideal_disc_vector: Option<DiscVectorBody>,
}

impl fmt::Debug for JobBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JobBody")
            .field("id", &self.id)
            .field("business_unit_id", &self.business_unit_id)
            .field("status", &self.status)
            .field("language", &self.language)
            .field("contract_type", &self.contract_type)
            .field("openings", &self.openings.len())
            .field("compliance", &self.compliance)
            .finish_non_exhaustive()
    }
}

/// A page of a business unit's jobs.
#[derive(Debug, Serialize, ToSchema)]
pub struct JobList {
    /// Newest first.
    pub items: Vec<JobBody>,
    /// Pass it as `cursor` for the next page; `null` on the last page.
    pub next_cursor: Option<String>,
}

/// A weighted criterion as a request gives it.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CriterionRequest {
    /// Assigned when missing; keep it to keep the criterion's identity.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub id: Option<Uuid>,
    /// 1 to 120 characters after trimming.
    pub name: String,
    /// At most 500 characters.
    #[serde(default)]
    pub description: String,
    /// 1 to 100. The weights of a job's criteria sum to exactly 100.
    pub weight: i64,
    #[serde(default)]
    pub must_have: bool,
}

/// The job's weighted criteria: 0 to 20 while a draft.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RequirementsRequest {
    #[serde(default)]
    pub criteria: Vec<CriterionRequest>,
}

/// A knockout question as a request gives it.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct KnockoutQuestionRequest {
    /// Assigned when missing.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub id: Option<Uuid>,
    /// 1 to 300 characters after trimming.
    pub question: String,
    pub disqualifying_answer: DisqualifyingAnswerName,
}

/// A scorecard attribute as a request gives it.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ScorecardAttributeRequest {
    /// Assigned when missing.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub id: Option<Uuid>,
    /// 1 to 120 characters after trimming.
    pub name: String,
    /// At most 500 characters.
    #[serde(default)]
    pub description: String,
    /// `null`, or the ID of a criterion of this job.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub criterion_id: Option<Uuid>,
}

/// The scorecard template: at most 20 attributes.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ScorecardTemplateRequest {
    #[serde(default)]
    pub attributes: Vec<ScorecardAttributeRequest>,
}

/// One opening of a job, as a request gives it.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct OpeningRequest {
    /// An opening of the job, to keep it; without one, a new `open` opening.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub id: Option<Uuid>,
    /// `YYYY-MM-DD`, or `null`.
    #[serde(default)]
    #[schema(format = "date")]
    pub target_start_date: Option<String>,
}

impl From<OpeningRequest> for OpeningInput {
    fn from(request: OpeningRequest) -> Self {
        Self {
            id: request.id.map(JobOpeningId::from_uuid),
            target_start_date: request.target_start_date,
        }
    }
}

/// A new draft job. Only `title` is required; everything else is checked when given, and
/// completeness is checked at submission.
// `Debug` leaves the staff free text out (spec §4).
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateJob {
    /// 1 to 200 characters after trimming.
    pub title: String,
    /// Default `en-US`.
    #[serde(default)]
    pub language: Option<JobLanguageName>,
    /// A contract type ID of the pack of `location_country_code`.
    #[serde(default)]
    pub contract_type: Option<String>,
    /// Default `onsite`.
    #[serde(default)]
    pub workplace_type: Option<WorkplaceTypeName>,
    /// ISO 3166-1 alpha-2, uppercase. Default: the business unit's country.
    #[serde(default)]
    pub location_country_code: Option<String>,
    /// ISO 3166-2, a subdivision of `location_country_code`, such as `US-CO`.
    #[serde(default)]
    pub location_subdivision_code: Option<String>,
    /// 1 to 120 characters after trimming.
    #[serde(default)]
    pub location_city: Option<String>,
    /// A postal code of `location_country_code`, stored in its pack's form.
    #[serde(default)]
    pub location_postal_code: Option<String>,
    /// 1 to 80 characters after trimming.
    #[serde(default)]
    #[schema(min_length = 1, max_length = 80)]
    pub department: Option<String>,
    /// Minor units of `currency`. Both bounds or neither; `0 ≤ min ≤ max ≤ 100000000000`.
    #[serde(default)]
    pub salary_min_cents: Option<i64>,
    #[serde(default)]
    pub salary_max_cents: Option<i64>,
    /// ISO 4217. Default: the business unit's currency.
    #[serde(default)]
    pub currency: Option<String>,
    /// Required with a salary, and only with one.
    #[serde(default)]
    pub salary_period: Option<SalaryPeriodName>,
    /// Plain text, at most 20,000 characters.
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub requirements_json: Option<RequirementsRequest>,
    /// At most 10.
    #[serde(default)]
    pub knockout_questions: Option<Vec<KnockoutQuestionRequest>>,
    #[serde(default)]
    pub scorecard_template: Option<ScorecardTemplateRequest>,
    /// Only `off` exists.
    #[serde(default)]
    pub autopilot_mode: Option<String>,
    /// RFC 3339. Until when the posting is offered to search engines; it never closes the job.
    #[serde(default)]
    #[schema(format = "date-time")]
    pub valid_through: Option<String>,
    /// 1 to 100 openings. Default: one opening without a target start date.
    #[serde(default)]
    pub openings: Option<Vec<OpeningRequest>>,
}

impl fmt::Debug for CreateJob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateJob")
            .field("language", &self.language)
            .field("contract_type", &self.contract_type)
            .field("location_country_code", &self.location_country_code)
            .field("currency", &self.currency)
            .finish_non_exhaustive()
    }
}

/// A member that is present, possibly `null`: `Some(None)` for `null`. A missing member stays
/// `None` through `#[serde(default)]`.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Changes to a draft job's content. Every member is optional; a missing member keeps its value.
/// The fields are those of `createJob`, without `openings`.
// `Debug` leaves the staff free text out (spec §4).
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateJob {
    #[serde(default)]
    #[schema(nullable = false)]
    pub title: Option<String>,
    #[serde(default)]
    #[schema(nullable = false)]
    pub language: Option<JobLanguageName>,
    /// `null` removes the contract type.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub contract_type: Option<Option<String>>,
    #[serde(default)]
    #[schema(nullable = false)]
    pub workplace_type: Option<WorkplaceTypeName>,
    /// A change keeps the contract type and the subdivision only if they belong to the new
    /// country, unless the same request changes them too.
    #[serde(default)]
    #[schema(nullable = false)]
    pub location_country_code: Option<String>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub location_subdivision_code: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub location_city: Option<Option<String>>,
    /// `null` clears the postal code.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub location_postal_code: Option<Option<String>>,
    /// `null` clears the department.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, min_length = 1, max_length = 80)]
    pub department: Option<Option<String>>,
    /// `null` on both bounds (and the period) removes the salary.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<i64>)]
    pub salary_min_cents: Option<Option<i64>>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<i64>)]
    pub salary_max_cents: Option<Option<i64>>,
    #[serde(default)]
    #[schema(nullable = false)]
    pub currency: Option<String>,
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<SalaryPeriodName>)]
    pub salary_period: Option<Option<SalaryPeriodName>>,
    #[serde(default)]
    #[schema(nullable = false)]
    pub description: Option<String>,
    /// Replaces every criterion.
    #[serde(default)]
    #[schema(nullable = false)]
    pub requirements_json: Option<RequirementsRequest>,
    /// Replaces every question.
    #[serde(default)]
    #[schema(nullable = false)]
    pub knockout_questions: Option<Vec<KnockoutQuestionRequest>>,
    /// Replaces every attribute.
    #[serde(default)]
    #[schema(nullable = false)]
    pub scorecard_template: Option<ScorecardTemplateRequest>,
    #[serde(default)]
    #[schema(nullable = false)]
    pub autopilot_mode: Option<String>,
    /// RFC 3339; `null` clears it. An open job's changes through `setJobValidThrough`.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, format = "date-time")]
    pub valid_through: Option<Option<String>>,
}

/// The new `valid_through` of an open job.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetJobValidThrough {
    /// RFC 3339, or `null` to clear it.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(required = true, format = "date-time")]
    pub valid_through: Option<String>,
}

impl fmt::Debug for UpdateJob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateJob")
            .field("language", &self.language)
            .field("contract_type", &self.contract_type)
            .field("location_country_code", &self.location_country_code)
            .field("currency", &self.currency)
            .finish_non_exhaustive()
    }
}

/// Query parameters of the list.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListJobsQuery {
    /// Only jobs in this status.
    #[serde(default)]
    pub status: Option<JobStatusName>,
    /// The `next_cursor` of the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// 1 to 100. Default 50.
    #[serde(default)]
    #[param(minimum = 1, maximum = 100)]
    pub limit: Option<u32>,
}

impl From<JobIssue> for FieldError {
    fn from(issue: JobIssue) -> Self {
        Self::with_code(issue.pointer, issue.code, issue.message)
    }
}

fn validation(issues: Vec<JobIssue>) -> ApiError {
    ApiError::Validation(issues.into_iter().map(FieldError::from).collect())
}

fn criteria(request: RequirementsRequest) -> Vec<CriterionInput> {
    request
        .criteria
        .into_iter()
        .map(|c| CriterionInput {
            id: c.id,
            name: c.name,
            description: c.description,
            weight: c.weight,
            must_have: c.must_have,
        })
        .collect()
}

fn knockout_questions(request: Vec<KnockoutQuestionRequest>) -> Vec<KnockoutQuestionInput> {
    request
        .into_iter()
        .map(|q| KnockoutQuestionInput {
            id: q.id,
            question: q.question,
            disqualifying_answer: q.disqualifying_answer.into(),
        })
        .collect()
}

fn scorecard_attributes(request: ScorecardTemplateRequest) -> Vec<AttributeInput> {
    request
        .attributes
        .into_iter()
        .map(|a| AttributeInput {
            id: a.id,
            name: a.name,
            description: a.description,
            criterion_id: a.criterion_id,
        })
        .collect()
}

/// Adds an `open` opening per date of `dates` to `job`, at `now`. The openings of one request
/// share `now`, and openings are listed by creation time and then ID, so their IDs ascend to keep
/// the request's order.
async fn add_openings(
    tx: &mut TenantTx,
    unit: ats_core::ids::BusinessUnitId,
    job: JobId,
    dates: Vec<Option<jiff::civil::Date>>,
    now: jiff::Timestamp,
) -> Result<(), ApiError> {
    let mut ids: Vec<JobOpeningId> = dates.iter().map(|_| JobOpeningId::new()).collect();
    ids.sort();
    for (id, target_start_date) in ids.into_iter().zip(dates) {
        repo::jobs::add_opening(tx, unit, job, id, target_start_date, now).await?;
    }
    Ok(())
}

/// A path ID that is not a UUID names no job: `404`.
pub(crate) fn job_id(raw: &str) -> Result<JobId, ApiError> {
    Uuid::parse_str(raw)
        .map(JobId::from_uuid)
        .map_err(|_| ApiError::NotFound)
}

pub(crate) fn created_by(ctx: &AuthContext) -> CreatedBy {
    ctx.created_by()
}

pub(crate) fn actor(ctx: &AuthContext) -> Actor {
    ctx.actor()
}

/// Before a change locks job `id`: the job is in the unit (`404` otherwise, like a job that does
/// not exist) and the caller has `jobs.manage` there (`403`). A caller who may not change the job
/// is refused without waiting for its row lock.
pub(crate) async fn require_manage(
    tx: &mut TenantTx,
    scope: &BusinessUnitScope,
    id: JobId,
) -> Result<(), ApiError> {
    let unit = scope.business_unit.id;
    repo::jobs::get(tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    scope.ctx.require_in(unit, UnitPermission::JobsManage)?;
    Ok(())
}

/// `409 job-state-conflict` unless `job` is a draft: only a draft's content and openings change
/// (spec §5.1, §5.2).
fn require_draft(job: &Job) -> Result<(), ApiError> {
    if job.status == JobStatus::Draft {
        Ok(())
    } else {
        Err(ApiError::JobStateConflict { status: job.status })
    }
}

pub(crate) fn created_by_body(created_by: CreatedBy) -> CreatedByBody {
    match created_by {
        CreatedBy::Candidate(_) => unreachable!("a job's principals are read as staff only"),
        CreatedBy::User(id) => CreatedByBody {
            kind: PrincipalKind::User,
            id: id.as_uuid(),
        },
        CreatedBy::ApiKey(id) => CreatedByBody {
            kind: PrincipalKind::ApiKey,
            id: id.as_uuid(),
        },
    }
}

fn opening_body(opening: &Opening) -> OpeningBody {
    OpeningBody {
        id: opening.id.as_uuid(),
        status: opening.status.into(),
        target_start_date: opening.target_start_date.map(|date| date.to_string()),
        filled_at: opening.filled_at.map(|at| at.to_string()),
        cancelled_at: opening.cancelled_at.map(|at| at.to_string()),
    }
}

fn headcount(openings: &[Opening]) -> HeadcountBody {
    let count = |status| {
        let n = openings.iter().filter(|o| o.status == status).count();
        u32::try_from(n).unwrap_or(u32::MAX)
    };
    HeadcountBody {
        total: u32::try_from(openings.len()).unwrap_or(u32::MAX),
        open: count(OpeningStatus::Open),
        filled: count(OpeningStatus::Filled),
        cancelled: count(OpeningStatus::Cancelled),
    }
}

/// The response for `job` with its `openings`.
pub(crate) fn body(job: Job, openings: &[Opening], pending: Option<&JobApproval>) -> JobBody {
    let compliance = JobGuardrail::check(&job.content).into();
    let JobContent {
        title,
        language,
        contract_type,
        workplace_type,
        location,
        currency,
        salary,
        description,
        department,
        requirements,
        knockout_questions,
        scorecard_template,
        autopilot_mode,
        valid_through,
    } = job.content;
    JobBody {
        id: job.id.as_uuid(),
        business_unit_id: job.business_unit_id.as_uuid(),
        status: job.status.into(),
        title,
        language: language.into(),
        contract_type,
        workplace_type: workplace_type.into(),
        location: JobLocationBody {
            place: LocationBody {
                country_code: location.country.as_str().to_owned(),
                subdivision_code: location.subdivision,
                city: location.city,
            },
            postal_code: location.postal_code,
        },
        salary: salary.map(|salary| SalaryBody {
            min_cents: salary.min_minor_units,
            max_cents: salary.max_minor_units,
            currency: currency.as_str().to_owned(),
            period: salary.period.into(),
        }),
        description,
        department,
        requirements_json: RequirementsBody {
            criteria: requirements
                .criteria
                .into_iter()
                .map(|c| CriterionBody {
                    id: c.id,
                    name: c.name,
                    description: c.description,
                    weight: c.weight,
                    must_have: c.must_have,
                })
                .collect(),
        },
        knockout_questions: knockout_questions
            .into_iter()
            .map(|q| KnockoutQuestionBody {
                id: q.id,
                question: q.question,
                disqualifying_answer: q.disqualifying_answer.into(),
            })
            .collect(),
        scorecard_template: ScorecardTemplateBody {
            attributes: scorecard_template
                .attributes
                .into_iter()
                .map(|a| ScorecardAttributeBody {
                    id: a.id,
                    name: a.name,
                    description: a.description,
                    criterion_id: a.criterion_id,
                })
                .collect(),
        },
        autopilot_mode: autopilot_mode.as_str().to_owned(),
        valid_through: valid_through.map(|at| at.to_string()),
        openings: openings.iter().map(opening_body).collect(),
        headcount: headcount(openings),
        pending_approval: pending.map(|approval| PendingApprovalBody {
            id: approval.id.as_uuid(),
            submitted_by: created_by_body(approval.submitted_by),
            submitted_at: approval.submitted_at.to_string(),
        }),
        created_by: created_by_body(job.created_by),
        created_at: job.created_at.to_string(),
        updated_at: job.updated_at.to_string(),
        opened_at: job.opened_at.map(|at| at.to_string()),
        closed_at: job.closed_at.map(|at| at.to_string()),
        filled_at: job.filled_at.map(|at| at.to_string()),
        compliance,
        // [`reveal_ideal_profiles`] fills it for a reader who may see it.
        ideal_disc_vector: None,
    }
}

/// Adds each job's ideal DISC profile for a caller who holds `assessments.read` in its unit
/// (assessments spec §7.2).
pub(crate) async fn reveal_ideal_profiles(
    tx: &mut TenantTx,
    permissions: &Permissions,
    jobs: &mut [JobBody],
) -> Result<(), ApiError> {
    let mut units: BTreeMap<Uuid, Vec<JobId>> = BTreeMap::new();
    for job in jobs.iter() {
        let unit = ats_core::ids::BusinessUnitId::from_uuid(job.business_unit_id);
        if permissions.has_in(unit, UnitPermission::AssessmentsRead) {
            units
                .entry(job.business_unit_id)
                .or_default()
                .push(JobId::from_uuid(job.id));
        }
    }
    for (unit, ids) in units {
        let unit = ats_core::ids::BusinessUnitId::from_uuid(unit);
        let mut profiles = ats_core::assessments::ideal::of_jobs(tx, unit, &ids).await?;
        for job in jobs.iter_mut() {
            job.ideal_disc_vector = job.ideal_disc_vector.take().or_else(|| {
                profiles
                    .remove(&JobId::from_uuid(job.id))
                    .map(DiscVectorBody::from)
            });
        }
    }
    Ok(())
}

/// `job` with its openings, read in `tx`.
pub(crate) async fn with_openings(
    tx: &mut TenantTx,
    scope: &BusinessUnitScope,
    job: Job,
) -> Result<JobBody, ApiError> {
    let unit = scope.business_unit.id;
    let openings = repo::jobs::openings(tx, unit, &[job.id]).await?;
    let pending = repo::job_workflow::pending_of(tx, unit, &[job.id]).await?;
    let mut response = body(job, &openings, pending.first());
    reveal_ideal_profiles(
        tx,
        scope.ctx.permissions(),
        std::slice::from_mut(&mut response),
    )
    .await?;
    Ok(response)
}

/// Create a draft job.
///
/// Needs `jobs.manage` in the unit. A draft needs only a title. The location defaults to the
/// unit's country and the currency to the unit's; the job gets one opening unless `openings`
/// says otherwise. Records `job.created` in the audit trail, with the job's ID only.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/jobs",
    tag = "jobs",
    operation_id = "createJob",
    params(("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID.")),
    request_body = CreateJob,
    responses(
        (status = 201, description = "The new draft job.", body = JobBody),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization, or it is archived and the caller lacks `business_units.manage`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Codes: `title.invalid_length`, `title.control_characters`, `location_country_code.unknown`, `location_subdivision_code.unknown`, `location_subdivision_code.not_in_country`, `location_city.invalid_length`, `location_city.control_characters`, `postal_code.invalid`, `department.invalid_length`, `department.control_characters`, `contract_type.not_in_pack`, `currency.unknown`, `salary.incomplete`, `salary.out_of_range`, `salary.min_above_max`, `salary_period.required`, `salary_period.without_salary`, `description.too_long`, `description.control_characters`, `requirements.too_many`, `requirements.weights_sum`, `criterion.duplicate_id`, `criterion.name_invalid_length`, `criterion.name_control_characters`, `criterion.description_too_long`, `criterion.description_control_characters`, `criterion.weight_out_of_range`, `knockout_questions.too_many`, `knockout_question.duplicate_id`, `knockout_question.invalid_length`, `knockout_question.control_characters`, `scorecard.too_many`, `scorecard_attribute.duplicate_id`, `scorecard_attribute.name_invalid_length`, `scorecard_attribute.name_control_characters`, `scorecard_attribute.description_too_long`, `scorecard_attribute.description_control_characters`, `scorecard_attribute.unknown_criterion`, `autopilot_mode.unavailable`, `openings.count`, `opening.target_start_date_invalid`, `opening.unknown_id`; or a field is missing, unknown, or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn create_job(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    ApiJson(request): ApiJson<CreateJob>,
) -> Result<(StatusCode, Json<JobBody>), ApiError> {
    let body = create_draft(&state, &scope, request, trace_id(&request_id)).await?;
    Ok((StatusCode::CREATED, Json(body)))
}

/// Creates a draft job of the scope's unit: the one operation of `createJob` and of the
/// `ats_create_job_draft` tool (ADR 0020 B2).
pub(crate) async fn create_draft(
    state: &AppState,
    scope: &BusinessUnitScope,
    request: CreateJob,
    trace_id: &str,
) -> Result<JobBody, ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::JobsManage)?;
    let country = CountryCode::parse(&scope.business_unit.country_code)
        .ok_or_else(|| ApiError::internal("a business unit holds an unknown country code"))?;
    let currency = Currency::parse(&scope.business_unit.currency_code)
        .ok_or_else(|| ApiError::internal("a business unit holds an unknown currency"))?;
    let mut input = ContentInput::new(request.title, country, currency);
    if let Some(language) = request.language {
        input.language = language.into();
    }
    input.contract_type = request.contract_type;
    if let Some(workplace_type) = request.workplace_type {
        input.workplace_type = workplace_type.into();
    }
    if let Some(code) = request.location_country_code {
        input.location_country_code = code;
    }
    input.location_subdivision_code = request.location_subdivision_code;
    input.location_city = request.location_city;
    input.location_postal_code = request.location_postal_code;
    input.department = request.department;
    input.salary_min = request.salary_min_cents;
    input.salary_max = request.salary_max_cents;
    if let Some(currency) = request.currency {
        input.currency = currency;
    }
    input.salary_period = request.salary_period.map(SalaryPeriod::from);
    if let Some(description) = request.description {
        input.description = description;
    }
    if let Some(requirements) = request.requirements_json {
        input.criteria = criteria(requirements);
    }
    if let Some(questions) = request.knockout_questions {
        input.knockout_questions = knockout_questions(questions);
    }
    if let Some(template) = request.scorecard_template {
        input.scorecard_attributes = scorecard_attributes(template);
    }
    if let Some(mode) = request.autopilot_mode {
        input.autopilot_mode = mode;
    }
    input.valid_through = request.valid_through;
    let requested = request
        .openings
        .map(|openings| openings.into_iter().map(OpeningInput::from).collect())
        .unwrap_or_else(|| {
            vec![OpeningInput {
                id: None,
                target_start_date: None,
            }]
        });
    let content = drafts::validate(input);
    let openings = drafts::plan_openings(&[], requested, "/openings");
    let (content, plan) = match (content, openings) {
        (Ok(content), Ok(plan)) => (content, plan),
        (content, openings) => {
            let mut issues = content.err().unwrap_or_default();
            issues.extend(openings.err().unwrap_or_default());
            return Err(validation(issues));
        }
    };
    let now = state.clock.now();
    let mut tx = scope.ctx.tenant_tx().await?;
    let job = repo::jobs::create(
        &mut tx,
        unit,
        JobId::new(),
        &content,
        created_by(&scope.ctx),
        now,
    )
    .await?;
    add_openings(&mut tx, unit, job.id, plan.add, now).await?;
    repo::audit_logs::append(
        &mut tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor: actor(&scope.ctx),
            subject: Subject::Job(job.id),
            event: AuditEvent::JobCreated,
            trace_id: TraceId::parse(trace_id),
            occurred_at: now,
        },
    )
    .await?;
    let job_id = job.id;
    let body = with_openings(&mut tx, scope, job).await?;
    tx.commit().await?;
    tracing::info!(job_id = %job_id, business_unit_id = %unit, "job created");
    Ok(body)
}

/// The bodies of `jobs`, in their order, with each unit's openings and pending approvals.
pub(crate) async fn bodies(tx: &mut TenantTx, jobs: Vec<Job>) -> Result<Vec<JobBody>, ApiError> {
    let mut units: BTreeMap<ats_core::ids::BusinessUnitId, Vec<JobId>> = BTreeMap::new();
    for job in &jobs {
        units.entry(job.business_unit_id).or_default().push(job.id);
    }
    let mut openings: BTreeMap<JobId, Vec<Opening>> = BTreeMap::new();
    let mut pending = Vec::new();
    for (unit, ids) in units {
        for opening in repo::jobs::openings(tx, unit, &ids).await? {
            openings.entry(opening.job_id).or_default().push(opening);
        }
        pending.extend(repo::job_workflow::pending_of(tx, unit, &ids).await?);
    }
    Ok(jobs
        .into_iter()
        .map(|job| {
            let openings = openings.remove(&job.id).unwrap_or_default();
            let pending = pending.iter().find(|approval| approval.job_id == job.id);
            body(job, &openings, pending)
        })
        .collect())
}

/// List a business unit's jobs.
///
/// Needs `jobs.read` in the unit. Newest first, `limit` per page (default 50, at most 100);
/// pass `next_cursor` back as `cursor` for the next page.
#[utoipa::path(
    get,
    path = "/v1/business-units/{business_unit_id}/jobs",
    tag = "jobs",
    operation_id = "listJobs",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ListJobsQuery,
    ),
    responses(
        (status = 200, description = "A page of the unit's jobs.", body = JobList),
        (status = 400, description = "Malformed Request: a query parameter has the wrong type, `status` is not a job status, `limit` is outside 1 to 100, or `cursor` is not one this API returned.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `jobs.read` in it.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization, or it is archived and the caller lacks `business_units.manage`.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_jobs(
    scope: BusinessUnitScope,
    Query(query): Query<ListJobsQuery>,
) -> Result<Json<JobList>, ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::JobsRead)?;
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ApiError::MalformedRequest);
    }
    let after = query
        .cursor
        .as_deref()
        .map(|text| ListCursor::decode(text).ok_or(ApiError::MalformedRequest))
        .transpose()?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    // One more than the page, to know whether another page follows.
    let mut found = repo::jobs::list(
        &mut tx,
        unit,
        query.status.map(JobStatus::from),
        after,
        limit + 1,
    )
    .await?;
    let more = found.len() > limit as usize;
    found.truncate(limit as usize);
    let ids: Vec<JobId> = found.iter().map(|job| job.id).collect();
    let openings = repo::jobs::openings(&mut tx, unit, &ids).await?;
    let pending = repo::job_workflow::pending_of(&mut tx, unit, &ids).await?;
    let next_cursor = found
        .last()
        .filter(|_| more)
        .map(|last| last.cursor().encode());
    let mut by_job: BTreeMap<JobId, Vec<Opening>> = BTreeMap::new();
    for opening in openings {
        by_job.entry(opening.job_id).or_default().push(opening);
    }
    let mut items: Vec<JobBody> = found
        .into_iter()
        .map(|job| {
            let openings = by_job.remove(&job.id).unwrap_or_default();
            let pending = pending.iter().find(|approval| approval.job_id == job.id);
            body(job, &openings, pending)
        })
        .collect();
    reveal_ideal_profiles(&mut tx, scope.ctx.permissions(), &mut items).await?;
    tx.commit().await?;
    Ok(Json(JobList { items, next_cursor }))
}

/// A job.
///
/// Needs `jobs.read` in the unit.
#[utoipa::path(
    get,
    path = "/v1/business-units/{business_unit_id}/jobs/{job_id}",
    tag = "jobs",
    operation_id = "getJob",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("job_id" = String, Path, format = "uuid", description = "The job's ID."),
    ),
    responses(
        (status = 200, description = "The job.", body = JobBody),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `jobs.read` in it.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_job(
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
) -> Result<Json<JobBody>, ApiError> {
    let id = job_id(&raw_id)?;
    let unit = scope.business_unit.id;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let job = repo::jobs::get(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    scope.ctx.require_in(unit, UnitPermission::JobsRead)?;
    let body = with_openings(&mut tx, &scope, job).await?;
    tx.commit().await?;
    Ok(Json(body))
}

/// Update a draft job.
///
/// Needs `jobs.manage` in the unit. Any content field of `createJob` may change; missing fields
/// keep their values, and the whole content is validated again. Only a `draft` changes.
#[utoipa::path(
    patch,
    path = "/v1/business-units/{business_unit_id}/jobs/{job_id}",
    tag = "jobs",
    operation_id = "updateJob",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("job_id" = String, Path, format = "uuid", description = "The job's ID."),
    ),
    request_body = UpdateJob,
    responses(
        (status = 200, description = "The job after the change.", body = JobBody),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Job State Conflict: the job is not a draft. `detail` names its status.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed, with the content codes of `createJob`.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn update_job(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    ApiJson(request): ApiJson<UpdateJob>,
) -> Result<Json<JobBody>, ApiError> {
    let id = job_id(&raw_id)?;
    let unit = scope.business_unit.id;
    let queue = fit::reevaluation_queue(&state, &scope, id).await?;
    let mut tx = scope.ctx.tenant_tx().await?;
    require_manage(&mut tx, &scope, id).await?;
    // Every change to a job locks its row first (ADR 0005 §1).
    let current = repo::jobs::get_for_update(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    require_draft(&current)?;
    let mut input = current.content.to_input();
    if let Some(title) = request.title {
        input.title = title;
    }
    if let Some(language) = request.language {
        input.language = language.into();
    }
    if let Some(contract_type) = request.contract_type {
        input.contract_type = contract_type;
    }
    if let Some(workplace_type) = request.workplace_type {
        input.workplace_type = workplace_type.into();
    }
    if let Some(code) = request.location_country_code {
        input.location_country_code = code;
    }
    if let Some(subdivision) = request.location_subdivision_code {
        input.location_subdivision_code = subdivision;
    }
    if let Some(city) = request.location_city {
        input.location_city = city;
    }
    if let Some(code) = request.location_postal_code {
        input.location_postal_code = code;
    }
    if let Some(department) = request.department {
        input.department = department;
    }
    if let Some(min) = request.salary_min_cents {
        input.salary_min = min;
    }
    if let Some(max) = request.salary_max_cents {
        input.salary_max = max;
    }
    if let Some(currency) = request.currency {
        input.currency = currency;
    }
    if let Some(period) = request.salary_period {
        input.salary_period = period.map(SalaryPeriod::from);
    }
    if let Some(description) = request.description {
        input.description = description;
    }
    if let Some(requirements) = request.requirements_json {
        input.criteria = criteria(requirements);
    }
    if let Some(questions) = request.knockout_questions {
        input.knockout_questions = knockout_questions(questions);
    }
    if let Some(template) = request.scorecard_template {
        input.scorecard_attributes = scorecard_attributes(template);
    }
    if let Some(mode) = request.autopilot_mode {
        input.autopilot_mode = mode;
    }
    if let Some(valid_through) = request.valid_through {
        input.valid_through = valid_through;
    }
    let content = drafts::validate(input).map_err(validation)?;
    if content == current.content {
        let body = with_openings(&mut tx, &scope, current).await?;
        tx.commit().await?;
        return Ok(Json(body));
    }
    let job = repo::jobs::update_content(&mut tx, unit, id, &content, state.clock.now())
        .await?
        .ok_or(ApiError::NotFound)?;
    if criteria_digest(&job.content.requirements.criteria)
        != criteria_digest(&current.content.requirements.criteria)
    {
        fit::reevaluate(queue, &mut tx, unit, id).await?;
    }
    let body = with_openings(&mut tx, &scope, job).await?;
    tx.commit().await?;
    tracing::info!(job_id = %id, business_unit_id = %unit, "job updated");
    Ok(Json(body))
}

/// Replace a draft job's openings.
///
/// Needs `jobs.manage` in the unit. The body is the job's whole set of openings afterwards, 1
/// to 100: an entry with the `id` of one of the job's openings keeps it (with the given target
/// start date), an entry without one adds an `open` opening, and an opening not listed is
/// removed. A `filled` opening is never removed. Only a `draft` changes.
#[utoipa::path(
    put,
    path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings",
    tag = "jobs",
    operation_id = "replaceJobOpenings",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("job_id" = String, Path, format = "uuid", description = "The job's ID."),
    ),
    request_body = Vec<OpeningRequest>,
    responses(
        (status = 200, description = "The job after the change.", body = JobBody),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Job State Conflict: the job is not a draft, and `detail` names its status; or an offer, withdrawn or declined ones included, names an opening the body leaves out, which therefore cannot be removed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Codes: `openings.count` (fewer than 1 or more than 100), `openings.filled_removed`, `opening.unknown_id`, `opening.duplicate_id`, `opening.target_start_date_invalid`; or a field is unknown or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn replace_job_openings(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    ApiJson(request): ApiJson<Vec<OpeningRequest>>,
) -> Result<Json<JobBody>, ApiError> {
    let id = job_id(&raw_id)?;
    let unit = scope.business_unit.id;
    let mut tx = scope.ctx.tenant_tx().await?;
    require_manage(&mut tx, &scope, id).await?;
    // Every change to a job or its openings locks the job's row first (ADR 0005 §1).
    let job = repo::jobs::get_for_update(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    require_draft(&job)?;
    let current: Vec<_> = repo::jobs::openings(&mut tx, unit, &[id])
        .await?
        .iter()
        .map(Opening::current)
        .collect();
    let plan = drafts::plan_openings(
        &current,
        request.into_iter().map(OpeningInput::from).collect(),
        "",
    )
    .map_err(validation)?;
    let now = state.clock.now();
    // An offer keeps the row of the opening it named (offers spec §5.1).
    if ats_core::offers::references_openings(&mut tx, unit, &plan.remove).await? {
        return Err(ApiError::OfferNamesOpening);
    }
    repo::jobs::remove_openings(&mut tx, unit, id, &plan.remove).await?;
    for (opening, target_start_date) in plan.keep {
        repo::jobs::set_opening_date(&mut tx, unit, id, opening, target_start_date).await?;
    }
    add_openings(&mut tx, unit, id, plan.add, now).await?;
    repo::jobs::touch(&mut tx, unit, id, now).await?;
    let job = repo::jobs::get(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    let body = with_openings(&mut tx, &scope, job).await?;
    tx.commit().await?;
    tracing::info!(job_id = %id, business_unit_id = %unit, "job openings replaced");
    Ok(Json(body))
}

/// Change or clear an open job's `valid_through`.
///
/// Needs `jobs.manage` in the unit. The date says until when the posting is offered to search
/// engines; it never closes the job. Only an `open` job changes here, so that a posting can be
/// extended; a draft takes the field in `updateJob`. A change records
/// `job.valid_through_changed` in the audit trail.
#[utoipa::path(
    put,
    path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/valid-through",
    tag = "jobs",
    operation_id = "setJobValidThrough",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("job_id" = String, Path, format = "uuid", description = "The job's ID."),
    ),
    request_body = SetJobValidThrough,
    responses(
        (status = 200, description = "The job after the change.", body = JobBody),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Job State Conflict: the job is not open. `detail` names its status.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Code: `valid_through.invalid`; or a field is missing, unknown, or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn set_job_valid_through(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    ApiJson(request): ApiJson<SetJobValidThrough>,
) -> Result<Json<JobBody>, ApiError> {
    let id = job_id(&raw_id)?;
    let unit = scope.business_unit.id;
    let indexing = state.indexing().await?;
    let mut tx = scope.ctx.tenant_tx().await?;
    require_manage(&mut tx, &scope, id).await?;
    let current = repo::jobs::get_for_no_key_update(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    if current.status != JobStatus::Open {
        return Err(ApiError::JobStateConflict {
            status: current.status,
        });
    }
    let valid_through = match request.valid_through.as_deref() {
        None => None,
        Some(value) => Some(
            drafts::parse_valid_through(value)
                .ok_or_else(|| validation(vec![drafts::valid_through_issue()]))?,
        ),
    };
    let previous = current.content.valid_through;
    if valid_through == previous {
        let body = with_openings(&mut tx, &scope, current).await?;
        tx.commit().await?;
        return Ok(Json(body));
    }
    let now = state.clock.now();
    let job = repo::jobs::set_valid_through(&mut tx, unit, id, valid_through, now)
        .await?
        .ok_or(ApiError::NotFound)?;
    indexing.job(&mut tx, id, IndexingAction::Updated).await?;
    repo::audit_logs::append(
        &mut tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor: actor(&scope.ctx),
            subject: Subject::Job(id),
            event: AuditEvent::JobValidThroughChanged {
                previous,
                valid_through,
            },
            trace_id: TraceId::parse(trace_id(&request_id)),
            occurred_at: now,
        },
    )
    .await?;
    let body = with_openings(&mut tx, &scope, job).await?;
    tx.commit().await?;
    tracing::info!(job_id = %id, business_unit_id = %unit, "job valid_through changed");
    Ok(Json(body))
}

/// A brief for the AI Job Architect: what the role is for, in the person's own words (spec
/// §7.7). Staff free text: it never appears in logs, Problem Details, or `audit_logs` details.
// `Debug` leaves the brief out (spec §4).
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ArchitectRequest {
    /// 1 to 4,000 characters.
    pub brief: String,
}

impl fmt::Debug for ArchitectRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ArchitectRequest")
            .field("brief_chars", &self.brief.chars().count())
            .finish()
    }
}

/// A job proposal drafted by the AI Job Architect. IDs are assigned by the server; the weights
/// sum to exactly 100. Nothing is stored until a person applies it with `PATCH`.
#[derive(Serialize, ToSchema)]
pub struct ProposalBody {
    pub title: String,
    /// Plain text, never HTML.
    pub description: String,
    pub criteria: Vec<CriterionBody>,
    pub knockout_questions: Vec<KnockoutQuestionBody>,
    pub scorecard_template: ScorecardTemplateBody,
}

/// How one AI Job Architect call was answered.
#[derive(Debug, Serialize, ToSchema)]
pub struct GenerationBody {
    /// The provider kind name, such as `fake` or `openai-compatible`.
    pub provider: String,
    pub model: String,
    /// The prompt version that produced the proposal.
    pub prompt_version: String,
    #[schema(value_type = String, format = "uuid")]
    pub usage_record_id: Uuid,
}

/// The answer of the AI Job Architect operation (spec §7.7).
#[derive(Serialize, ToSchema)]
pub struct ArchitectBody {
    pub proposal: ProposalBody,
    /// The legal guardrail's findings on the proposal, as if it were the job's content.
    pub compliance: ComplianceBody,
    pub generation: GenerationBody,
}

impl fmt::Debug for ArchitectBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The proposal is staff free text in the making: only the generation record shows.
        f.debug_struct("ArchitectBody")
            .field("compliance", &self.compliance)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

/// `422 validation-failed` unless `brief` is 1 to 4,000 characters and not all whitespace.
fn require_valid_brief(brief: &str) -> Result<(), ApiError> {
    let chars = brief.chars().count();
    if !(1..=ats_core::jobs::architect::MAX_BRIEF_CHARS).contains(&chars) || brief.trim().is_empty()
    {
        return Err(ApiError::Validation(vec![FieldError::with_code(
            "/brief",
            "brief.invalid_length",
            "Enter a brief of 1 to 4,000 characters.",
        )]));
    }
    Ok(())
}

async fn persist_architect(
    scope: &BusinessUnitScope,
    record: &ats_core::ai::UsageRecord,
    entry: &NewAuditEntry,
) -> Result<(), ApiError> {
    let mut tx = scope.ctx.tenant_tx().await?;
    ats_core::ai::PgUsageStore::finalize_architect(&mut tx, record, entry).await?;
    tx.commit().await?;
    Ok(())
}

/// Drafts a job proposal with the AI Job Architect.
///
/// Needs `jobs.manage` in the unit, and the job must be a `draft`. The brief and the job's
/// fields go to the LLM gateway as delimited untrusted input; the proposal comes back in the
/// job's language with normalized weights and its guardrail report. Nothing is stored on the
/// job. Every call the gateway was reached for writes one `job.ai_draft_generated` audit row
/// without the brief or proposal text (ADR 0005 §3).
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/architect",
    tag = "jobs",
    operation_id = "architectJob",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("job_id" = String, Path, format = "uuid", description = "The job's ID."),
    ),
    request_body = ArchitectRequest,
    responses(
        (status = 200, description = "The drafted proposal, its guardrail report, and the generation record. Nothing is stored on the job.", body = ArchitectBody),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "AI Not Configured: the organization has no usable LLM configuration; or Job State Conflict: the job is not a draft. `detail` names which.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 413, description = "Payload Too Large: the rendered prompt exceeds the configured input limit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Code: `brief.invalid_length`; or the brief is missing, unknown members are present, or a field has the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate Limited or Budget Exhausted: the gateway's rate limit or token budget is reached. `Retry-After` says when to retry.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: generation accounting could not be confirmed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 502, description = "Upstream Failed: the provider failed, or its answer still violated the output schema after the repair attempt.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn architect_job(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    ApiJson(request): ApiJson<ArchitectRequest>,
) -> Result<Json<ArchitectBody>, ApiError> {
    use ats_core::ai::{AiCallContext, LlmError};
    use ats_core::jobs::architect::{DraftError, draft_reserved};

    let id = job_id(&raw_id)?;
    let unit = scope.business_unit.id;
    require_valid_brief(&request.brief)?;
    // First transaction: read the job and commit. No transaction stays open across the AI
    // call (ADR 0005 §3).
    let content = {
        let mut tx = scope.ctx.tenant_tx().await?;
        let job = repo::jobs::get(&mut tx, unit, id)
            .await?
            .ok_or(ApiError::NotFound)?;
        scope.ctx.require_in(unit, UnitPermission::JobsManage)?;
        require_draft(&job)?;
        let content = job.content;
        tx.commit().await?;
        content
    };
    let Some(gateway) = state.llm_gateway.as_ref() else {
        return Err(ApiError::AiNotConfigured);
    };
    let ctx = AiCallContext {
        organization_id: scope.ctx.organization_id.as_uuid(),
        purpose: ats_core::jobs::architect::PURPOSE,
        request_id: trace_id(&request_id).to_owned(),
    };
    gateway.admit_authoring(ctx.organization_id, actor(&scope.ctx))?;
    let gateway = gateway.clone();
    // Dropping the HTTP future detaches this task. No transaction spans provider I/O.
    tokio::spawn(async move {
        let actor = actor(&scope.ctx);
        let usage_record_id = ats_core::ai::PgUsageStore::new(state.pool.clone())
            .reserve_architect(&ctx, unit, id, actor, gateway.settings())
            .await
            .map_err(ApiError::service_unavailable)?;
        let (result, record) =
            draft_reserved(&gateway, &ctx, &content, &request.brief, usage_record_id).await;
        let (outcome, finding_rule_ids) = match &result {
            Ok(drafted) => {
                let mut finding_rule_ids: Vec<String> = Vec::new();
                for finding in &drafted.compliance.findings {
                    if !finding_rule_ids.iter().any(|id| id == finding.rule_id) {
                        finding_rule_ids.push(finding.rule_id.to_owned());
                    }
                }
                ("success", finding_rule_ids)
            }
            Err(error) => (error.outcome(), Vec::new()),
        };
        let entry = NewAuditEntry {
            business_unit_id: Some(unit),
            actor,
            subject: Subject::Job(id),
            event: AuditEvent::JobAiDraftGenerated {
                provider: record.provider.map(|p| p.as_str()),
                model: record.model.clone(),
                prompt_version: ats_core::jobs::architect::PROMPT_VERSION.to_owned(),
                usage_record_id,
                outcome,
                finding_rule_ids,
            },
            trace_id: TraceId::parse(&ctx.request_id),
            occurred_at: state.clock.now(),
        };
        if persist_architect(&scope, &record, &entry).await.is_err() {
            // Retry only the guarded transaction. Recovery handles prolonged outages.
            if persist_architect(&scope, &record, &entry).await.is_err() {
                tracing::error!(%usage_record_id, "generation accounting awaits recovery");
            }
            return Err(ApiError::service_unavailable(
                "generation accounting failed",
            ));
        }
        match result {
            Ok(drafted) => {
                let content = drafted.content;
                Ok(Json(ArchitectBody {
                    proposal: ProposalBody {
                        title: content.title,
                        description: content.description,
                        criteria: content
                            .requirements
                            .criteria
                            .into_iter()
                            .map(|c| CriterionBody {
                                id: c.id,
                                name: c.name,
                                description: c.description,
                                weight: c.weight,
                                must_have: c.must_have,
                            })
                            .collect(),
                        knockout_questions: content
                            .knockout_questions
                            .into_iter()
                            .map(|q| KnockoutQuestionBody {
                                id: q.id,
                                question: q.question,
                                disqualifying_answer: q.disqualifying_answer.into(),
                            })
                            .collect(),
                        scorecard_template: ScorecardTemplateBody {
                            attributes: content
                                .scorecard_template
                                .attributes
                                .into_iter()
                                .map(|a| ScorecardAttributeBody {
                                    id: a.id,
                                    name: a.name,
                                    description: a.description,
                                    criterion_id: a.criterion_id,
                                })
                                .collect(),
                        },
                    },
                    compliance: drafted.compliance.into(),
                    generation: GenerationBody {
                        provider: drafted.generation.provider.as_str().to_owned(),
                        model: drafted.generation.model,
                        prompt_version: drafted.generation.prompt_version.to_owned(),
                        usage_record_id: drafted.generation.usage_record_id,
                    },
                }))
            }
            Err(error) => Err(match error {
                DraftError::Gateway {
                    error: LlmError::NotConfigured,
                    ..
                } => ApiError::AiNotConfigured,
                DraftError::Gateway { error, .. } => ApiError::from(error),
                DraftError::InvalidProposal { .. } => ApiError::from(LlmError::SchemaViolation),
            }),
        }
    })
    .await
    .map_err(ApiError::service_unavailable)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nullable_members_tell_a_missing_member_from_null() {
        let missing: UpdateJob = serde_json::from_str("{}").unwrap();
        assert!(missing.contract_type.is_none() && missing.salary_min_cents.is_none());
        let null: UpdateJob = serde_json::from_str(
            r#"{"contract_type":null,"salary_min_cents":null,"salary_period":null}"#,
        )
        .unwrap();
        assert_eq!(null.contract_type, Some(None));
        assert_eq!(null.salary_min_cents, Some(None));
        assert_eq!(null.salary_period, Some(None));
    }

    #[test]
    fn unknown_members_are_rejected_at_every_level() {
        for body in [
            r#"{"title":"T","status":"open"}"#,
            r#"{"title":"T","requirements_json":{"criteria":[],"extra":1}}"#,
            r#"{"title":"T","requirements_json":{"criteria":[{"name":"N","weight":100,"x":1}]}}"#,
            r#"{"title":"T","knockout_questions":[{"question":"Q","disqualifying_answer":"no","x":1}]}"#,
            r#"{"title":"T","scorecard_template":{"attributes":[{"name":"N","x":1}]}}"#,
            r#"{"title":"T","openings":[{"x":1}]}"#,
        ] {
            assert!(serde_json::from_str::<CreateJob>(body).is_err(), "{body}");
        }
        assert!(serde_json::from_str::<UpdateJob>(r#"{"openings":[]}"#).is_err());
    }

    #[test]
    fn briefs_are_required_and_unknown_members_are_rejected() {
        assert!(serde_json::from_str::<ArchitectRequest>(r#"{"brief":"x"}"#).is_ok());
        assert!(serde_json::from_str::<ArchitectRequest>(r#"{"brief":"x","y":1}"#).is_err());
        assert!(serde_json::from_str::<ArchitectRequest>(r#"{}"#).is_err());
        assert!(require_valid_brief("x".repeat(4_001).as_str()).is_err());
        assert!(require_valid_brief("   ").is_err());
        assert!(require_valid_brief("a brief").is_ok());
    }

    #[test]
    fn requests_and_bodies_never_show_job_text_in_debug_output() {
        let secret = "Confidential Rocket Engineer";
        let create: CreateJob = serde_json::from_str(&format!(
            r#"{{"title":"{secret}","description":"{secret}","location_city":"{secret}"}}"#
        ))
        .unwrap();
        let update: UpdateJob = serde_json::from_str(&format!(
            r#"{{"title":"{secret}","description":"{secret}"}}"#
        ))
        .unwrap();
        let architect: ArchitectRequest =
            serde_json::from_str(&format!(r#"{{"brief":"{secret}"}}"#)).unwrap();
        for shown in [
            format!("{create:?}"),
            format!("{update:?}"),
            format!("{architect:?}"),
        ] {
            assert!(!shown.contains("Confidential"), "{shown}");
        }
    }

    /// The OpenAPI document lists each closed set with the values the server reads and writes,
    /// not the Rust variant names. Every type made by `api_enum!` is checked here.
    #[test]
    fn enum_schemas_list_the_values_on_the_wire() {
        fn check<T>(document: &serde_json::Value, schema: &str, all: &[T], stored: usize)
        where
            T: Serialize + serde::de::DeserializeOwned + PartialEq + fmt::Debug,
        {
            assert_eq!(
                all.len(),
                stored,
                "{schema}: one API value per stored value"
            );
            let wire: Vec<serde_json::Value> = all
                .iter()
                .map(|value| serde_json::to_value(value).unwrap())
                .collect();
            let listed = &document["components"]["schemas"][schema]["enum"];
            assert_eq!(listed, &serde_json::Value::Array(wire), "{schema}");
            for (value, expected) in listed.as_array().unwrap().iter().zip(all) {
                let read: T = serde_json::from_value(value.clone()).unwrap();
                assert_eq!(&read, expected, "{schema}");
            }
        }
        let document: serde_json::Value = serde_json::from_str(&crate::openapi::to_json()).unwrap();
        let d = &document;
        check(d, "JobStatusName", JobStatusName::ALL, JobStatus::ALL.len());
        check(
            d,
            "OpeningStatusName",
            OpeningStatusName::ALL,
            OpeningStatus::ALL.len(),
        );
        check(
            d,
            "JobLanguageName",
            JobLanguageName::ALL,
            JobLanguage::ALL.len(),
        );
        check(
            d,
            "WorkplaceTypeName",
            WorkplaceTypeName::ALL,
            WorkplaceType::ALL.len(),
        );
        check(
            d,
            "SalaryPeriodName",
            SalaryPeriodName::ALL,
            SalaryPeriod::ALL.len(),
        );
        check(
            d,
            "DisqualifyingAnswerName",
            DisqualifyingAnswerName::ALL,
            DisqualifyingAnswer::ALL.len(),
        );
    }

    #[test]
    fn api_names_match_the_stored_names() {
        for &status in JobStatus::ALL {
            let name = serde_json::to_value(JobStatusName::from(status)).unwrap();
            assert_eq!(name, status.as_str());
            assert_eq!(JobStatus::from(JobStatusName::from(status)), status);
        }
        for &status in OpeningStatus::ALL {
            assert_eq!(
                serde_json::to_value(OpeningStatusName::from(status)).unwrap(),
                status.as_str()
            );
        }
        for &language in JobLanguage::ALL {
            assert_eq!(
                serde_json::to_value(JobLanguageName::from(language)).unwrap(),
                language.as_str()
            );
        }
        for &kind in WorkplaceType::ALL {
            assert_eq!(
                serde_json::to_value(WorkplaceTypeName::from(kind)).unwrap(),
                kind.as_str()
            );
        }
        for &period in SalaryPeriod::ALL {
            assert_eq!(
                serde_json::to_value(SalaryPeriodName::from(period)).unwrap(),
                period.as_str()
            );
        }
        for &answer in DisqualifyingAnswer::ALL {
            assert_eq!(
                serde_json::to_value(DisqualifyingAnswerName::from(answer)).unwrap(),
                answer.as_str()
            );
        }
    }
}
