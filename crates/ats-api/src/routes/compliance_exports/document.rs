//! JSON response types shared by the route schema and the Enterprise assembler.

use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

/// A complete compliance pack. The `pack` field identifies the document shape.
#[derive(Debug, Serialize, ToSchema)]
#[serde(untagged)]
pub enum ComplianceExportDocument {
    Dpo(DpoDocument),
    EuAiAct(EuAiActDocument),
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DpoPack {
    Dpo,
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EuAiActPack {
    EuAiAct,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ExportMetadata {
    pub format_version: u32,
    #[schema(format = "date-time")]
    pub generated_at: String,
    pub period: ExportPeriod,
    pub notes: Vec<&'static str>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ExportPeriod {
    #[schema(format = "date-time")]
    pub from: String,
    #[schema(format = "date-time")]
    pub to: String,
    #[schema(value_type = Option<String>, required = true, format = "uuid")]
    pub business_unit_id: Option<Uuid>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DpoDocument {
    pub pack: DpoPack,
    #[serde(flatten)]
    pub metadata: ExportMetadata,
    pub privacy_requests: PrivacyRequestReport,
    pub consent_ledger: Vec<ConsentTotals>,
    pub erasures: ErasureReport,
    pub retention_settings: Vec<RetentionSetting>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct EuAiActDocument {
    pub pack: EuAiActPack,
    #[serde(flatten)]
    pub metadata: ExportMetadata,
    pub chain_verification: ChainVerification,
    pub ai_audit_log: AiAuditLog,
    pub inventory: Vec<InventoryItem>,
    pub human_review: HumanReviewReport,
    pub ai_notice_versions: Vec<ConsentTotals>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PrivacyRequestReport {
    pub register: Vec<PrivacyRequest>,
    pub deadline_adherence: Vec<DeadlineAdherence>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PrivacyRequest {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub business_unit_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub candidate_id: Uuid,
    pub kind: String,
    pub status: String,
    #[schema(required = true)]
    pub resolution: Option<String>,
    pub requested_by: String,
    #[schema(value_type = Option<String>, required = true, format = "uuid")]
    pub ai_audit_entry_id: Option<Uuid>,
    #[schema(format = "date-time")]
    pub created_at: String,
    #[schema(format = "date-time")]
    pub due_at: String,
    #[schema(format = "date-time", required = true)]
    pub completed_at: Option<String>,
    pub deadline_status: &'static str,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DeadlineAdherence {
    pub kind: String,
    pub total: u64,
    pub resolved_on_time: u64,
    pub resolved_late: u64,
    pub unresolved_overdue: u64,
    pub unresolved_within_deadline: u64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ConsentTotals {
    pub purpose: String,
    pub notice_pack_id: String,
    pub notice_version: u32,
    pub granted: u64,
    pub withdrawn: u64,
    pub expired: u64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ErasureReport {
    pub counts: Vec<ErasureCount>,
    pub events: Vec<ErasureEvent>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ErasureCount {
    pub action: String,
    pub total: u64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ErasureEvent {
    #[schema(value_type = String, format = "uuid")]
    pub audit_entry_id: Uuid,
    #[schema(value_type = Option<String>, required = true, format = "uuid")]
    pub business_unit_id: Option<Uuid>,
    pub action: String,
    #[schema(value_type = Option<String>, required = true, format = "uuid")]
    pub candidate_id: Option<Uuid>,
    #[schema(value_type = Option<String>, required = true, format = "uuid")]
    pub request_id: Option<Uuid>,
    pub objects: u64,
    #[schema(format = "date-time")]
    pub occurred_at: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RetentionSetting {
    #[schema(value_type = String, format = "uuid")]
    pub business_unit_id: Uuid,
    pub country_code: String,
    pub archived: bool,
    #[schema(required = true)]
    pub own_days: Option<u32>,
    pub pack_default_days: u32,
    pub pack_min_days: u32,
    pub pack_max_days: u32,
    pub legal_hold_days: u32,
    pub effective_days: u32,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ChainVerification {
    pub verified: bool,
    pub entries: u64,
    pub erased_entries: u64,
    pub head: ChainHead,
    #[schema(value_type = Option<String>, required = true, format = "uuid")]
    pub first_broken_entry_id: Option<Uuid>,
    #[schema(required = true)]
    pub broken_reason: Option<&'static str>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ChainHead {
    pub chain_seq: i64,
    pub row_hash: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AiAuditLog {
    pub entries_total: usize,
    pub entries: Vec<ComplianceAiAuditEntry>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ComplianceAiAuditEntry {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub business_unit_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub candidate_id: Uuid,
    #[schema(required = true)]
    pub purpose: Option<&'static str>,
    #[schema(value_type = String, format = "uuid")]
    pub consent_id: Uuid,
    pub feature: String,
    pub llm_purpose: String,
    pub provider: String,
    pub model: String,
    pub prompt_version: String,
    pub weights: Vec<CriterionWeight>,
    /// The ranking settings of a talent pool entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub talent_search: Option<crate::routes::ai_audit_logs::TalentSearchWeightsBody>,
    /// A keyed digest for comparison only. The verifier cannot recompute it from stored data.
    pub input_digest_comparison_only: String,
    pub payload_digest: String,
    /// Null on a score computed from stored embeddings and on a `talent.search` or
    /// `talent.rediscovery` entry.
    #[schema(required = true, value_type = Option<String>, format = "uuid")]
    pub usage_record_id: Option<Uuid>,
    #[schema(required = true)]
    pub request_id: Option<String>,
    #[schema(format = "date-time")]
    pub occurred_at: String,
    pub chain_version: i32,
    pub chain_seq: i64,
    pub prev_hash: String,
    pub row_hash: String,
    pub payload_erased: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CriterionWeight {
    /// The criterion's ID on an entry that records it by ID; null on one that recorded only a
    /// name.
    #[schema(value_type = Option<String>, format = "uuid")]
    pub criterion_id: Option<Uuid>,
    /// The job's name for the criterion. The ID once the evaluation was erased.
    pub name: String,
    pub weight: u32,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct InventoryItem {
    pub feature: String,
    pub llm_purpose: String,
    pub provider: String,
    pub model: String,
    pub prompt_version: String,
    pub evaluations: u64,
    #[schema(format = "date-time")]
    pub first_used: String,
    #[schema(format = "date-time")]
    pub last_used: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct HumanReviewReport {
    pub evaluations: u64,
    pub with_review_request: u64,
    pub share_basis_points: u32,
    pub outcomes: Vec<ReviewOutcome>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ReviewOutcome {
    pub status: String,
    #[schema(required = true)]
    pub resolution: Option<String>,
    pub total: u64,
}
