//! The Enterprise compliance export packs (consent and privacy spec §7.9; ADR 0004 §8).
//!
//! This module only assembles a document from the values of [`ats_core::privacy::reports`]. It
//! runs no SQL of its own, and it holds no candidate PII: a candidate is an ID. The route, the
//! permission checks, and the verification limit are in `ats-api`.

use ats_api::routes::compliance_exports::document::{
    AiAuditLog, ChainHead, ChainVerification, ComplianceAiAuditEntry, ComplianceExportDocument,
    ConsentTotals, CriterionWeight, DeadlineAdherence, DpoDocument, DpoPack, ErasureCount,
    ErasureEvent, ErasureReport, EuAiActDocument, EuAiActPack, ExportMetadata, ExportPeriod,
    HumanReviewReport, InventoryItem, PrivacyRequest, PrivacyRequestReport, RetentionSetting,
    ReviewOutcome,
};
use ats_core::ai::BoxFuture;
use ats_core::extensions::compliance::{
    ComplianceDocument, ComplianceError, ComplianceExportRequest, ComplianceExporter, Pack,
};
use ats_core::privacy::reports::{self, DpoData, EuAiActData, Window};
use ats_core::repo::reports::{ConsentTotalsRow, RegisterRow};
use ats_core::tenancy::TenantTx;
use jiff::Timestamp;

/// The Enterprise exporter of the `dpo` and `eu_ai_act` packs.
#[derive(Debug, Clone, Copy, Default)]
pub struct EnterpriseExporter;

impl ComplianceExporter for EnterpriseExporter {
    fn available(&self) -> bool {
        true
    }

    fn export<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        request: ComplianceExportRequest,
    ) -> BoxFuture<'a, Result<ComplianceDocument, ComplianceError>> {
        Box::pin(async move {
            let ComplianceExportRequest {
                pack,
                window,
                now,
                verification,
            } = request;
            let metadata = metadata(pack, window, now);
            let document = match pack {
                Pack::Dpo => ComplianceExportDocument::Dpo(dpo_document(
                    metadata,
                    reports::dpo(tx, window, now).await?,
                    now,
                )),
                Pack::EuAiAct => ComplianceExportDocument::EuAiAct(eu_ai_act_document(
                    metadata,
                    reports::eu_ai_act(tx, window, now, verification).await?,
                )),
            };
            Ok(ComplianceDocument(serde_json::to_value(document)?))
        })
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn metadata(pack: Pack, window: Window, now: Timestamp) -> ExportMetadata {
    let mut notes = vec![
        "The period starts at `from` and ends before `to`.",
        "No candidate's name, email, phone, or free text is in this document: a candidate appears by ID only.",
    ];
    if pack == Pack::EuAiAct {
        notes.push(
            "`input_digest_comparison_only` is for comparison only: the inputs are not stored, so it cannot be recomputed from Veytor's data and it is not proof of what was sent to the provider. Chain verification never checks it.",
        );
        notes.push(
            "Keep each export: `chain_verification.head` is an outside copy of the chain head at `generated_at`.",
        );
    }
    ExportMetadata {
        format_version: 1,
        generated_at: now.to_string(),
        period: ExportPeriod {
            from: window.from.to_string(),
            to: window.to.to_string(),
            business_unit_id: window.unit.map(|unit| unit.as_uuid()),
        },
        notes,
    }
}

fn dpo_document(metadata: ExportMetadata, data: DpoData, now: Timestamp) -> DpoDocument {
    DpoDocument {
        pack: DpoPack::Dpo,
        metadata,
        privacy_requests: PrivacyRequestReport {
            register: data
                .requests
                .into_iter()
                .map(|row| request(row, now))
                .collect(),
            deadline_adherence: data
                .adherence
                .into_iter()
                .map(|row| DeadlineAdherence {
                    kind: row.kind,
                    total: row.total,
                    resolved_on_time: row.resolved_on_time,
                    resolved_late: row.resolved_late,
                    unresolved_overdue: row.unresolved_overdue,
                    unresolved_within_deadline: row.unresolved_within_deadline,
                })
                .collect(),
        },
        consent_ledger: data.consents.into_iter().map(consent_totals).collect(),
        erasures: ErasureReport {
            counts: data
                .erasures
                .counts
                .into_iter()
                .map(|(action, total)| ErasureCount { action, total })
                .collect(),
            events: data
                .erasures
                .events
                .into_iter()
                .map(|row| ErasureEvent {
                    audit_entry_id: row.audit_entry_id,
                    business_unit_id: row.business_unit_id,
                    action: row.action,
                    candidate_id: row.candidate_id,
                    request_id: row.request_id,
                    objects: row.objects,
                    occurred_at: row.occurred_at.to_string(),
                })
                .collect(),
        },
        retention_settings: data
            .retention
            .into_iter()
            .map(|unit| RetentionSetting {
                business_unit_id: unit.business_unit_id.as_uuid(),
                country_code: unit.country_code,
                archived: unit.archived,
                own_days: unit.own_days,
                pack_default_days: unit.default_days,
                pack_min_days: unit.min_days,
                pack_max_days: unit.max_days,
                legal_hold_days: unit.legal_hold_days,
                effective_days: unit.effective_days,
            })
            .collect(),
    }
}

/// Whether the request met its deadline, as of `now`.
fn deadline_status(row: &RegisterRow, now: Timestamp) -> &'static str {
    match row.completed_at {
        Some(done) if done <= row.due_at => "resolved_on_time",
        Some(_) => "resolved_late",
        None if row.due_at < now => "overdue",
        None => "within_deadline",
    }
}

fn request(row: RegisterRow, now: Timestamp) -> PrivacyRequest {
    let deadline_status = deadline_status(&row, now);
    PrivacyRequest {
        id: row.id,
        business_unit_id: row.business_unit_id,
        candidate_id: row.candidate_id,
        kind: row.kind,
        status: row.status,
        resolution: row.resolution,
        requested_by: row.requested_by,
        ai_audit_entry_id: row.ai_audit_entry_id,
        created_at: row.created_at.to_string(),
        due_at: row.due_at.to_string(),
        completed_at: row.completed_at.map(|at| at.to_string()),
        deadline_status,
    }
}

fn consent_totals(row: ConsentTotalsRow) -> ConsentTotals {
    ConsentTotals {
        purpose: row.purpose,
        notice_pack_id: row.notice_pack_id,
        notice_version: row.notice_version,
        granted: row.granted,
        withdrawn: row.withdrawn,
        expired: row.expired,
    }
}

fn eu_ai_act_document(metadata: ExportMetadata, data: EuAiActData) -> EuAiActDocument {
    let chain = data.chain;
    EuAiActDocument {
        pack: EuAiActPack::EuAiAct,
        metadata,
        chain_verification: ChainVerification {
            verified: chain.verified,
            entries: chain.entries,
            erased_entries: chain.erased_entries,
            head: ChainHead {
                chain_seq: chain.head.chain_seq,
                row_hash: hex(&chain.head.row_hash),
            },
            first_broken_entry_id: chain.first_broken_entry_id,
            broken_reason: chain.broken_reason.map(|reason| reason.as_str()),
        },
        ai_audit_log: AiAuditLog {
            entries_total: data.entries.len(),
            entries: data
                .entries
                .into_iter()
                .map(|entry| ComplianceAiAuditEntry {
                    id: entry.id.as_uuid(),
                    business_unit_id: entry.business_unit_id.as_uuid(),
                    candidate_id: entry.candidate_id.as_uuid(),
                    purpose: entry.purpose.map(|purpose| purpose.as_str()),
                    consent_id: entry.consent_id.as_uuid(),
                    feature: entry.feature,
                    llm_purpose: entry.llm_purpose,
                    provider: entry.provider,
                    model: entry.model,
                    prompt_version: entry.prompt_version,
                    weights: entry
                        .weights
                        .criteria
                        .into_iter()
                        .map(|criterion| CriterionWeight {
                            name: criterion.name,
                            weight: criterion.weight,
                        })
                        .collect(),
                    input_digest_comparison_only: hex(&entry.input_digest),
                    payload_digest: hex(&entry.payload_digest),
                    usage_record_id: entry.usage_record_id,
                    request_id: Some(entry.request_id).filter(|id| !id.is_empty()),
                    occurred_at: entry.occurred_at.to_string(),
                    chain_version: entry.chain_version,
                    chain_seq: entry.chain_seq,
                    prev_hash: hex(&entry.prev_hash),
                    row_hash: hex(&entry.row_hash),
                    payload_erased: !entry.has_payload,
                })
                .collect(),
        },
        inventory: data
            .inventory
            .into_iter()
            .map(|row| InventoryItem {
                feature: row.feature,
                llm_purpose: row.llm_purpose,
                provider: row.provider,
                model: row.model,
                prompt_version: row.prompt_version,
                evaluations: row.evaluations,
                first_used: row.first_used.to_string(),
                last_used: row.last_used.to_string(),
            })
            .collect(),
        human_review: HumanReviewReport {
            evaluations: data.review.evaluations,
            with_review_request: data.review.with_review_request,
            share_basis_points: data.review.share_basis_points,
            outcomes: data
                .review
                .outcomes
                .into_iter()
                .map(|row| ReviewOutcome {
                    status: row.status,
                    resolution: row.resolution,
                    total: row.total,
                })
                .collect(),
        },
        ai_notice_versions: data
            .ai_notice_versions
            .into_iter()
            .map(consent_totals)
            .collect(),
    }
}
