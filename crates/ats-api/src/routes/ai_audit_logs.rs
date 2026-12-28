//! The AI audit log (consent and privacy spec §5.4, §7.7): one hash-chained entry per AI
//! operation on a candidate's data, and the verification of the organization's chain.
//!
//! - Reading the log needs `privacy.read`; it is paginated.
//! - Verification reads the whole chain of the organization, so it needs `privacy.manage`
//!   (owner and admin users, never an API key) and runs at most 5 times per organization per
//!   hour (decision B4). The 6th run answers `429` with `Retry-After` and records nothing.
//! - `input_digest` is labelled "comparison only" everywhere (decision B3).

use crate::error::Query;
use ats_core::auth::permissions::OrgPermission;
use ats_core::ids::{BusinessUnitId, CandidateId};
use ats_core::privacy::ai_audit::{
    self, AiAuditCursor, AiAuditEntry, AiAuditFilter, BrokenReason, ChainReport, VerifyThrottle,
};
use ats_core::privacy::ai_audit::{TalentSearchKind, TalentSearchWeights};
use ats_core::privacy::audit::TraceId;
use ats_core::talent::rediscovery::RunFilter;
use axum::extract::State;
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::AuthContext;
use crate::error::{ApiError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;

/// Lowercase hex digits of `bytes`.
fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The default and the largest page.
pub const DEFAULT_LIMIT: u32 = 50;
pub const MAX_LIMIT: u32 = 100;

/// One criterion of an evaluation and its relative weight.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WeightedCriterionBody {
    /// The criterion's ID on an entry that records it by ID; null on one that recorded only a
    /// name.
    #[schema(value_type = Option<String>, format = "uuid")]
    pub criterion_id: Option<Uuid>,
    /// The job's name for the criterion. The ID once the evaluation was erased.
    pub name: String,
    pub weight: u32,
}

/// The criteria and weights an evaluation used. They describe the job, not the person.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WeightsBody {
    pub criteria: Vec<WeightedCriterionBody>,
    /// The ranking settings of a talent pool entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub talent_search: Option<TalentSearchWeightsBody>,
}

/// The talent pool's ranking settings. `kind` and `rrf_k` are constants; `filter` is data of the
/// job, the same on every entry of one rediscovery run.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct TalentSearchWeightsBody {
    /// `structured`, `natural` or `rediscovery`. Absent on a profile embedding's entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub rrf_k: Option<u32>,
    /// The filter a rediscovery run derived from its job. Absent on every other entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub filter: Option<RediscoveryFilterBody>,
}

/// A rediscovery run's filter, as it was stored and hashed: an absent member did not filter.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RediscoveryFilterBody {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub experience: Option<RediscoveryExperienceBody>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub location: Option<RediscoveryLocationBody>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub compensation: Option<RediscoveryCompensationBody>,
    pub contract_types: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
pub struct RediscoveryExperienceBody {
    pub min_years: u32,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RediscoveryLocationBody {
    pub country_code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub postal_code: Option<String>,
    /// In the unit's distance unit; only with a postal code.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub radius: Option<u32>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RediscoveryCompensationBody {
    /// Minor units of `currency`.
    pub max_cents: i64,
    pub currency: String,
    pub period: String,
}

impl From<RunFilter> for RediscoveryFilterBody {
    fn from(filter: RunFilter) -> Self {
        Self {
            experience: filter
                .experience
                .map(|experience| RediscoveryExperienceBody {
                    min_years: experience.min_years,
                }),
            location: filter.location.map(|location| RediscoveryLocationBody {
                country_code: location.country_code,
                postal_code: location.postal_code,
                radius: location.radius,
            }),
            compensation: filter.compensation.map(|pay| RediscoveryCompensationBody {
                max_cents: pay.max_cents,
                currency: pay.currency,
                period: pay.period,
            }),
            contract_types: filter.contract_types,
        }
    }
}

impl From<TalentSearchWeights> for TalentSearchWeightsBody {
    fn from(weights: TalentSearchWeights) -> Self {
        Self {
            kind: weights.kind.map(TalentSearchKind::as_str),
            rrf_k: weights.rrf_k,
            filter: weights.filter.map(Into::into),
        }
    }
}

/// One entry of the AI audit log. It holds no personal data: the evaluation itself is kept apart
/// and erased with the candidate.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AiAuditLogEntry {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub business_unit_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub candidate_id: Uuid,
    /// `ai_scoring` or `interview_recording`.
    pub purpose: String,
    /// The granted consent ledger row that authorized the operation.
    #[schema(value_type = String, format = "uuid")]
    pub consent_id: Uuid,
    /// The feature's stable name, such as `resume.score`.
    pub feature: String,
    /// The LLM gateway purpose of the call.
    pub llm_purpose: String,
    pub provider: String,
    pub model: String,
    /// The version of the trusted instructions.
    pub prompt_version: String,
    pub weights: WeightsBody,
    /// Input digest (comparison only): HMAC-SHA-256 of the canonical inputs under the entry's salt, 64 lowercase hex digits.
    /// It is not proof of what was sent, and chain verification never checks it.
    /// comparison only: the inputs are not stored, so this cannot be recomputed from Veytor's data.
    /// While the salt exists, a copy of the claimed inputs can be compared with it; after erasure, nothing can.
    pub input_digest: String,
    /// HMAC-SHA-256 of the evaluation under the entry's salt, 64 lowercase hex digits.
    pub payload_digest: String,
    /// The LLM gateway usage record of the call. Null on a score computed from stored embeddings
    /// and on a `talent.search` or `talent.rediscovery` entry.
    #[schema(required = true, value_type = Option<String>, format = "uuid")]
    pub usage_record_id: Option<Uuid>,
    /// The request ID of the request or job that made the call, when Veytor generated it.
    pub request_id: Option<String>,
    #[schema(format = "date-time")]
    pub occurred_at: String,
    /// The canonical encoding version (`1` = `talvoro.ai-audit.v1`, `2` = `talvoro.ai-audit.v2`).
    pub chain_version: i32,
    /// The entry's position in the organization's chain, from 1.
    pub chain_seq: i64,
    /// The previous entry's `row_hash` (32 zero bytes for the first), 64 lowercase hex digits.
    pub prev_hash: String,
    /// SHA-256 of `prev_hash` and the entry's canonical encoding, 64 lowercase hex digits.
    pub row_hash: String,
    /// `true` once the evaluation was erased with the candidate. The entry still verifies.
    pub payload_erased: bool,
}

impl From<AiAuditEntry> for AiAuditLogEntry {
    fn from(entry: AiAuditEntry) -> Self {
        Self {
            id: entry.id.as_uuid(),
            business_unit_id: entry.business_unit_id.as_uuid(),
            candidate_id: entry.candidate_id.as_uuid(),
            purpose: entry
                .purpose
                .map(|purpose| purpose.as_str().to_owned())
                .unwrap_or_default(),
            consent_id: entry.consent_id.as_uuid(),
            feature: entry.feature,
            llm_purpose: entry.llm_purpose,
            provider: entry.provider,
            model: entry.model,
            prompt_version: entry.prompt_version,
            weights: WeightsBody {
                criteria: entry
                    .weights
                    .criteria
                    .into_iter()
                    .map(|criterion| WeightedCriterionBody {
                        criterion_id: criterion.criterion_id,
                        name: criterion.name,
                        weight: criterion.weight,
                    })
                    .collect(),
                talent_search: entry.weights.talent_search.map(Into::into),
            },
            input_digest: to_hex(&entry.input_digest),
            payload_digest: to_hex(&entry.payload_digest),
            usage_record_id: entry.usage_record_id,
            request_id: Some(entry.request_id).filter(|id| !id.is_empty()),
            occurred_at: entry.occurred_at.to_string(),
            chain_version: entry.chain_version,
            chain_seq: entry.chain_seq,
            prev_hash: to_hex(&entry.prev_hash),
            row_hash: to_hex(&entry.row_hash),
            payload_erased: !entry.has_payload,
        }
    }
}

/// A page of the AI audit log.
#[derive(Debug, Serialize, ToSchema)]
pub struct AiAuditLogList {
    /// Newest first.
    pub items: Vec<AiAuditLogEntry>,
    /// Pass it as `cursor` for the next page; `null` on the last page.
    pub next_cursor: Option<String>,
}

/// Query parameters of the AI audit log.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListAiAuditLogsQuery {
    /// Only entries about this candidate.
    #[serde(default)]
    #[param(value_type = Option<String>, format = "uuid")]
    pub candidate_id: Option<Uuid>,
    /// Only entries about candidates of this business unit.
    #[serde(default)]
    #[param(value_type = Option<String>, format = "uuid")]
    pub business_unit_id: Option<Uuid>,
    /// The `next_cursor` of the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// 1 to 100. Default 50.
    #[serde(default)]
    #[param(minimum = 1, maximum = 100)]
    pub limit: Option<u32>,
}

/// The AI audit log.
///
/// Needs `privacy.read`. Newest first, `limit` per page (default 50, at most 100); pass
/// `next_cursor` back as `cursor` for the next page. Filters on a candidate or a business unit of
/// another organization return no entries.
#[utoipa::path(
    get,
    path = "/v1/ai-audit-logs",
    tag = "privacy",
    operation_id = "listAiAuditLogs",
    params(ListAiAuditLogsQuery),
    responses(
        (status = 200, description = "A page of the organization's AI audit log.", body = AiAuditLogList),
        (status = 400, description = "Malformed Request: a query parameter has the wrong type, `limit` is outside 1 to 100, or `cursor` is not one this API returned.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `privacy.read`.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_ai_audit_logs(
    State(_state): State<AppState>,
    ctx: AuthContext,
    Query(query): Query<ListAiAuditLogsQuery>,
) -> Result<Json<AiAuditLogList>, ApiError> {
    ctx.require(OrgPermission::PrivacyRead)?;
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ApiError::MalformedQuery);
    }
    let after = query
        .cursor
        .as_deref()
        .map(|text| AiAuditCursor::decode(text).ok_or(ApiError::MalformedQuery))
        .transpose()?;
    let filter = AiAuditFilter {
        business_unit_id: query.business_unit_id.map(BusinessUnitId::from_uuid),
        candidate_id: query.candidate_id.map(CandidateId::from_uuid),
    };
    let mut tx = ctx.tenant_tx().await?;
    let mut entries = ai_audit::list(&mut tx, filter, after, limit + 1).await?;
    tx.commit().await?;
    let more = entries.len() > limit as usize;
    entries.truncate(limit as usize);
    let next_cursor = entries
        .last()
        .filter(|_| more)
        .map(|last| AiAuditCursor(last.chain_seq).encode());
    Ok(Json(AiAuditLogList {
        items: entries.into_iter().map(AiAuditLogEntry::from).collect(),
        next_cursor,
    }))
}

/// Why the chain does not verify.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BrokenReasonBody {
    /// An entry's `chain_seq` is not the previous one plus 1: an entry was removed. Reported at
    /// the first entry after the gap.
    SequenceGap,
    /// An entry's `prev_hash` is not the previous entry's `row_hash`.
    PrevHashMismatch,
    /// An entry's stored bytes changed: its `row_hash` does not match.
    RowHashMismatch,
    /// An entry's evaluation changed: its `payload_digest` does not match.
    PayloadMismatch,
    /// An entry has no evaluation, and its candidate is not anonymized.
    PayloadMissing,
    /// The last entry is not the chain head: the last entry was removed.
    HeadMismatch,
}

impl From<BrokenReason> for BrokenReasonBody {
    fn from(reason: BrokenReason) -> Self {
        match reason {
            BrokenReason::SequenceGap => Self::SequenceGap,
            BrokenReason::PrevHashMismatch => Self::PrevHashMismatch,
            BrokenReason::RowHashMismatch => Self::RowHashMismatch,
            BrokenReason::PayloadMismatch => Self::PayloadMismatch,
            BrokenReason::PayloadMissing => Self::PayloadMissing,
            BrokenReason::HeadMismatch => Self::HeadMismatch,
        }
    }
}

/// The chain head: the organization's last entry.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ChainHeadBody {
    /// `0` before the first entry.
    pub chain_seq: i64,
    /// 64 lowercase hex digits; 32 zero bytes before the first entry.
    pub row_hash: String,
}

/// The outcome of a chain verification.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AiAuditChainVerification {
    /// `true` when every entry and the head check out.
    pub verified: bool,
    /// Every entry of the organization's chain.
    pub entries: u64,
    /// Entries whose evaluation was erased with an anonymized candidate. They still verify.
    pub erased_entries: u64,
    pub head: ChainHeadBody,
    /// The first entry that does not check out. Absent when verified, and for `head_mismatch`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub first_broken_entry_id: Option<Uuid>,
    /// Absent when verified.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub broken_reason: Option<BrokenReasonBody>,
}

impl From<ChainReport> for AiAuditChainVerification {
    fn from(report: ChainReport) -> Self {
        Self {
            verified: report.verified,
            entries: report.entries,
            erased_entries: report.erased_entries,
            head: ChainHeadBody {
                chain_seq: report.head.chain_seq,
                row_hash: to_hex(&report.head.row_hash),
            },
            first_broken_entry_id: report.first_broken_entry_id,
            broken_reason: report.broken_reason.map(BrokenReasonBody::from),
        }
    }
}

/// Verify the AI audit chain.
///
/// Recomputes the organization's hash chain in `chain_seq` order and checks its end against the
/// chain head, then records `ai_audit.chain_verified`. Needs `privacy.manage` (owner and admin
/// users; never an API key). At most 5 runs per organization per hour: the next run answers
/// `429` with `Retry-After` until the hour ends, and records nothing.
/// It never checks `input_digest` against anything: the inputs are not stored.
#[utoipa::path(
    post,
    path = "/v1/ai-audit-logs/verify",
    tag = "privacy",
    operation_id = "verifyAiAuditLogs",
    responses(
        (status = 200, description = "The verification ran; `verified` says whether the chain checks out.", body = AiAuditChainVerification),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `privacy.manage` (every API key), or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (
            status = 429,
            description = "Rate Limited: the organization ran 5 verifications this hour.",
            body = ProblemDetails,
            content_type = "application/problem+json",
            headers(("Retry-After" = u64, description = "Seconds until the limit resets.")),
        ),
    ),
)]
pub async fn verify_ai_audit_logs(
    State(state): State<AppState>,
    ctx: AuthContext,
    request_id: Option<Extension<RequestId>>,
) -> Result<Json<AiAuditChainVerification>, ApiError> {
    ctx.require(OrgPermission::PrivacyManage)?;
    let now = state.clock.now();
    if let Err(retry_after) = VerifyThrottle::new(state.pool.clone())
        .take(ctx.organization_id, now)
        .await?
    {
        return Err(ApiError::RateLimited { retry_after });
    }
    let actor = ctx.actor();
    let mut tx = ctx.tenant_tx().await?;
    let report =
        ai_audit::verify_and_record(&mut tx, actor, TraceId::parse(trace_id(&request_id)), now)
            .await?;
    tx.commit().await?;
    Ok(Json(report.into()))
}
