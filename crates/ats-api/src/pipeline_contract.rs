//! Wire types and OpenAPI operations for the pipeline contract (ATS-004 §§7.2–7.4 and 7.11).

use ats_core::auth::permissions::{Permissions, UnitPermission};
use ats_core::ids::BusinessUnitId;
use ats_core::repo::applications::ScorecardStatus;
use serde::{Deserialize, Deserializer, Serialize};
use utoipa::openapi::RefOr;
use utoipa::openapi::schema::{AdditionalProperties, Schema};
use utoipa::{IntoParams, OpenApi, ToSchema};
use uuid::Uuid;

use crate::error::ProblemDetails;
use crate::resume_matching_contract::Distance;
use crate::routes::jobs::JobStatusName;
use crate::routes::patch::present;

/// An optional member that must be non-null when present.
fn non_null<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PipelineStageCategory {
    Active,
    Hired,
    Rejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PipelineStageDefaultKey {
    Applied,
    Screening,
    Interview,
    Offer,
    Hired,
    Rejected,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum StageEntryAutomation {
    SendCandidateEmail {
        #[schema(value_type = String, format = "uuid")]
        id: Uuid,
        #[schema(min_length = 1, max_length = 200)]
        subject: String,
        #[schema(min_length = 1, max_length = 5000)]
        body: String,
    },
    NotifyUsers {
        #[schema(value_type = String, format = "uuid")]
        id: Uuid,
        #[schema(value_type = Vec<String>, format = "uuid", min_items = 1, max_items = 20)]
        user_ids: Vec<Uuid>,
        #[serde(
            default,
            deserialize_with = "non_null",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(nullable = false, max_length = 1000)]
        message: Option<String>,
    },
    /// Assessment dispatch is disabled until the stage-entry worker supports it.
    SendAssessment {
        #[schema(value_type = String, format = "uuid")]
        id: Uuid,
        #[schema(value_type = String, format = "uuid")]
        template_id: Uuid,
        #[serde(
            default,
            deserialize_with = "non_null",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(nullable = false, minimum = 0, maximum = 100)]
        passing_score: Option<i64>,
        #[serde(
            default,
            deserialize_with = "non_null",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
        advance_to_stage_id: Option<Uuid>,
        #[serde(
            default,
            deserialize_with = "non_null",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(nullable = false, minimum = 1, maximum = 30, default = 7)]
        expires_in_days: Option<i64>,
    },
}

/// Omit the ID to let the server allocate it.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum StageEntryAutomationInput {
    SendCandidateEmail {
        #[serde(
            default,
            deserialize_with = "non_null",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
        id: Option<Uuid>,
        #[schema(min_length = 1, max_length = 200)]
        subject: String,
        #[schema(min_length = 1, max_length = 5000)]
        body: String,
    },
    NotifyUsers {
        #[serde(
            default,
            deserialize_with = "non_null",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
        id: Option<Uuid>,
        #[schema(value_type = Vec<String>, format = "uuid", min_items = 1, max_items = 20)]
        user_ids: Vec<Uuid>,
        #[serde(
            default,
            deserialize_with = "non_null",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(nullable = false, max_length = 1000)]
        message: Option<String>,
    },
    /// Assessment dispatch is disabled until the stage-entry worker supports it.
    SendAssessment {
        #[serde(
            default,
            deserialize_with = "non_null",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
        id: Option<Uuid>,
        #[schema(value_type = String, format = "uuid")]
        template_id: Uuid,
        #[serde(
            default,
            deserialize_with = "non_null",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(nullable = false, minimum = 0, maximum = 100)]
        passing_score: Option<i64>,
        #[serde(
            default,
            deserialize_with = "non_null",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
        advance_to_stage_id: Option<Uuid>,
        #[serde(
            default,
            deserialize_with = "non_null",
            skip_serializing_if = "Option::is_none"
        )]
        /// Defaults to seven days when omitted.
        #[schema(nullable = false, minimum = 1, maximum = 30)]
        expires_in_days: Option<i64>,
    },
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelineStage {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub job_id: Uuid,
    pub category: PipelineStageCategory,
    #[schema(required = true)]
    pub default_key: Option<PipelineStageDefaultKey>,
    #[schema(required = true)]
    pub name: Option<String>,
    pub position: String,
    #[serde(default)]
    #[schema(required = true, max_items = 5)]
    pub entry_automations: Vec<StageEntryAutomation>,
    pub has_scorecard_template: bool,
    #[schema(required = true, format = DateTime)]
    pub archived_at: Option<String>,
    #[schema(format = DateTime)]
    pub created_at: String,
    #[schema(format = DateTime)]
    pub updated_at: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct PipelineStages {
    pub items: Vec<PipelineStage>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListPipelineStages {
    #[param(default = false)]
    pub include_archived: Option<bool>,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreatePipelineStage {
    /// Reuse this key to recover the stage from the same create attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub request_key: Option<Uuid>,
    #[schema(min_length = 1, max_length = 60)]
    pub name: String,
    /// Place the stage first when omitted or null.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub after_stage_id: Option<Uuid>,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdatePipelineStage {
    /// Omit to keep the name. Null restores the translated name of a default stage.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Option<String>, min_length = 1, max_length = 60)]
    pub name: Option<Option<String>>,
    /// Omit to keep the position. Null moves the stage first.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub after_stage_id: Option<Option<Uuid>>,
    #[serde(
        default,
        deserialize_with = "non_null",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false, max_items = 5)]
    pub entry_automations: Option<Vec<StageEntryAutomationInput>>,
    /// Compare the saved automations under the stage-write lock before replacing them.
    #[serde(
        default,
        deserialize_with = "non_null",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false, max_items = 5)]
    pub expected_entry_automations: Option<Vec<StageEntryAutomation>>,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreatePipelineApplication {
    #[schema(value_type = String, format = "uuid")]
    pub candidate_id: Uuid,
}

#[derive(Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PipelineFilters {
    /// A partial match on the candidate's name or email, case- and accent-insensitive. At least
    /// three letters or digits after folding (`422 search.too_short`); `422 search.unavailable`
    /// for a viewer who sees the name or the email masked.
    #[param(max_length = 100)]
    pub q: Option<String>,
    /// Time in the current stage: `stage_entered_at` at or after this time.
    #[param(format = DateTime)]
    pub entered_after: Option<String>,
    /// Time in the current stage: `stage_entered_at` before this time.
    #[param(format = DateTime)]
    pub entered_before: Option<String>,
    /// Scorecard status over the application's counters, every stage included.
    #[param(value_type = Option<ScorecardStatus>)]
    pub scorecards: Option<String>, // text: a bad value answers 422 with a pointer
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct GetPipelineBoard {
    #[param(value_type = Option<i32>, minimum = 1, maximum = 100, default = 50)]
    pub limit_per_stage: Option<String>,
    #[serde(flatten)]
    #[param(ignore)]
    pub filters: PipelineFilters,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct GetPipelineEvents {
    /// Opaque cursor from the board read's `events_position` (or a frame's `id`). A
    /// `Last-Event-ID` header wins over it.
    pub after: Option<String>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListPipelineApplications {
    #[param(value_type = String, format = "uuid")]
    pub stage_id: Uuid,
    /// Opaque keyset cursor from the preceding page.
    pub cursor: Option<String>,
    #[param(value_type = Option<i32>, minimum = 1, maximum = 100, default = 50)]
    pub limit: Option<String>,
    #[serde(flatten)]
    #[param(ignore)]
    pub filters: PipelineFilters,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelineCandidate {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(required = true)]
    pub full_name: Option<String>,
    #[schema(required = true)]
    pub email: Option<String>,
    pub anonymized: bool,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelineScorecardCounts {
    pub requested: u16,
    pub submitted: u16,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelineApplicationCard {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub job_id: Uuid,
    pub candidate: PipelineCandidate,
    #[schema(value_type = String, format = "uuid")]
    pub stage_id: Uuid,
    /// Where the application came from.
    pub source: crate::fast_apply_contract::ApplicationSource,
    /// Grows with every committed move; a move sends it back.
    #[serde(default)]
    #[schema(required = true)]
    pub revision: i64,
    #[schema(format = DateTime)]
    pub stage_entered_at: String,
    #[schema(format = DateTime)]
    pub created_at: String,
    pub scorecards: PipelineScorecardCounts,
    /// The match score. A score never reorders the board.
    pub fit: crate::resume_matching_contract::FitSummary,
    pub unconfirmed: bool,
    pub confirmed_after_move: bool,
    /// The resume document of the application has an authenticity warning.
    #[serde(default)]
    #[schema(required = true)]
    pub authenticity_warning: bool,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelineApplicationPage {
    pub items: Vec<PipelineApplicationCard>,
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct CandidateApplications {
    pub items: Vec<PipelineApplicationCard>,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelineBoardColumn {
    pub stage: PipelineStage,
    pub application_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub matched_count: Option<u64>,
    #[serde(flatten)]
    pub page: PipelineApplicationPage,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelineBoardJob {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub title: String,
    pub status: JobStatusName,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelineBoard {
    pub job: PipelineBoardJob,
    pub stages: Vec<PipelineBoardColumn>,
    /// The live-event position this read covers (spec §7.10): pass it as `after` when
    /// opening the board's stream. Opaque; compare it for equality only.
    pub events_position: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PipelinePrincipalKind {
    User,
    ApiKey,
    Assessment,
    Automated,
    /// The candidate, for an application that a Fast Apply confirmation created.
    Candidate,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelinePrincipal {
    pub kind: PipelinePrincipalKind,
    #[schema(value_type = Option<String>, format = "uuid", required = true)]
    pub id: Option<Uuid>,
}

impl PipelinePrincipal {
    /// Both automated sources have the same wire representation without unit-level
    /// assessment access. The board stream carries only stage and application IDs.
    pub fn for_reader(self, permissions: &Permissions, unit: BusinessUnitId) -> Self {
        if matches!(
            self.kind,
            PipelinePrincipalKind::Assessment | PipelinePrincipalKind::ApiKey
        ) && !permissions.has_in(unit, UnitPermission::AssessmentsRead)
        {
            return Self {
                kind: PipelinePrincipalKind::Automated,
                id: None,
            };
        }
        self
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelineTransition {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = Option<String>, format = "uuid", required = true)]
    pub from_stage_id: Option<Uuid>,
    #[schema(value_type = String, format = "uuid")]
    pub to_stage_id: Uuid,
    pub moved_by: PipelinePrincipal,
    #[schema(format = DateTime)]
    pub moved_at: String,
    #[schema(value_type = Option<String>, format = "uuid", required = true)]
    pub bulk_move_id: Option<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PipelineAutomationType {
    SendAssessment,
    SendCandidateEmail,
    NotifyUsers,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PipelineAutomationStatus {
    Pending,
    Sending,
    Sent,
    Skipped,
    Failed,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PipelineAutomationOutcome {
    AlreadySent,
    TemplateArchived,
    ComplianceBlocked,
    ResultVoided,
    StageLeft,
    CandidateErased,
    NoEmail,
    NoRecipient,
    /// The offer was signed through a shared link.
    SharedRecord,
    SendFailed,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelineAutomationRun {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub transition_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub automation_id: Uuid,
    #[serde(rename = "type")]
    pub automation_type: PipelineAutomationType,
    pub status: PipelineAutomationStatus,
    #[schema(required = true)]
    pub outcome_code: Option<PipelineAutomationOutcome>,
    #[schema(format = DateTime, required = true)]
    pub completed_at: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelineApplication {
    #[serde(flatten)]
    pub card: PipelineApplicationCard,
    /// Most recent transition first.
    pub history: Vec<PipelineTransition>,
    #[serde(default)]
    #[schema(required = true)]
    pub automation_runs: Vec<PipelineAutomationRun>,
    /// Null for an application without submissions.
    #[serde(default)]
    #[schema(required = true)]
    pub intake: Option<crate::fast_apply_contract::ApplicationIntake>,
    /// The resume document in effect: the selected one while it is eligible, else the newest
    /// eligible one. Null when the application has none.
    #[serde(default)]
    #[schema(required = true, value_type = Option<String>, format = "uuid")]
    pub resume_document_id: Option<Uuid>,
    /// From the candidate to the job, in the business unit's distance unit. Null for a remote
    /// job, a missing or unknown postal code, or when masked for the caller (listed in
    /// `masked_fields`). It is shown, never scored.
    #[serde(default)]
    #[schema(required = true)]
    pub distance: Option<Distance>,
    #[serde(default)]
    #[schema(required = true)]
    pub masked_fields: Vec<String>,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MovePipelineApplication {
    #[schema(value_type = String, format = "uuid")]
    pub from_stage_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub to_stage_id: Uuid,
    /// The application's `revision` as the caller read it.
    pub expected_revision: i64,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BulkStageMoveItem {
    #[schema(value_type = String, format = "uuid")]
    pub application_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub from_stage_id: Uuid,
    pub expected_revision: i64,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MovePipelineApplications {
    #[schema(value_type = String, format = "uuid")]
    pub to_stage_id: Uuid,
    #[schema(min_items = 1, max_items = 100)]
    pub items: Vec<BulkStageMoveItem>,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct BulkStageMove {
    #[schema(value_type = String, format = "uuid")]
    pub bulk_move_id: Uuid,
    pub items: Vec<PipelineApplication>,
}

/// An application intake can return a duplicate application, job state, or pipeline conflict.
#[derive(Serialize, ToSchema)]
pub struct PipelineIntakeConflict<'a> {
    #[serde(flatten)]
    pub problem: ProblemDetails<'a>,
    /// The existing application ID, present for application-exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
    pub application_id: Option<Uuid>,
}

/// An application move can return a stage or pipeline conflict.
#[derive(Serialize, ToSchema)]
pub struct PipelineMoveConflict<'a> {
    #[serde(flatten)]
    pub problem: ProblemDetails<'a>,
    /// Present for a stage conflict.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
    pub current_stage_id: Option<Uuid>,
    /// The application's current revision, for a stage conflict.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub revision: Option<i64>,
    /// The offer that holds the application, for `offer-live`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
    pub offer_id: Option<Uuid>,
}

/// An application with a live offer, in a refused bulk move.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct LiveOfferApplication {
    #[schema(value_type = String, format = "uuid")]
    pub application_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub offer_id: Uuid,
}

/// `offer-exists` names the live offer.
#[derive(Serialize, ToSchema)]
pub struct OfferProblem<'a> {
    #[serde(flatten)]
    pub problem: ProblemDetails<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
    pub offer_id: Option<Uuid>,
}

#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct StalePipelineApplication {
    #[schema(value_type = String, format = "uuid")]
    pub application_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub current_stage_id: Uuid,
    pub revision: i64,
}

/// A bulk move can return a stage or pipeline conflict.
#[derive(Serialize, ToSchema)]
pub struct BulkPipelineMoveConflict<'a> {
    #[serde(flatten)]
    pub problem: ProblemDetails<'a>,
    /// Present for a stage conflict, with an entry for each stale application.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, min_items = 1, max_items = 100)]
    pub items: Option<Vec<StalePipelineApplication>>,
    /// Present for `offer-live`: every application a live offer holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, min_items = 1, max_items = 100)]
    pub offers: Option<Vec<LiveOfferApplication>>,
}

#[derive(OpenApi)]
#[openapi(
    components(schemas(ScorecardStatus)),
    tags((name = "pipeline", description = "Pipeline stages, applications, and stage moves.")),
)]
struct PipelineContract;

pub(crate) fn document() -> utoipa::openapi::OpenApi {
    PipelineContract::openapi()
}

pub(crate) fn enforce_automation_input_schema(document: &mut utoipa::openapi::OpenApi) {
    // Utoipa does not carry deny_unknown_fields over to internally tagged enum branches.
    let schemas = &mut document
        .components
        .as_mut()
        .expect("pipeline schemas")
        .schemas;
    for name in [
        StageEntryAutomationInput::name(),
        StageEntryAutomation::name(),
    ] {
        let input = schemas
            .get_mut(name.as_ref())
            .expect("stage entry automation input schema");
        let RefOr::T(Schema::OneOf(variants)) = input else {
            unreachable!("stage entry automation inputs have a oneOf schema");
        };
        for variant in &mut variants.items {
            let RefOr::T(Schema::Object(object)) = variant else {
                unreachable!("each stage entry automation input is an inline object");
            };
            object.additional_properties = Some(Box::new(AdditionalProperties::FreeForm(false)));
        }
    }
}
