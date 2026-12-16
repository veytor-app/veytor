//! The Enterprise compliance export packs (consent and privacy spec §7.9; ADR 0004 §8).
//!
//! This module only assembles a document from the values of [`ats_core::privacy::reports`]. It
//! runs no SQL of its own, and it holds no candidate PII: a candidate is an ID. The route, the
//! permission checks, and the verification limit are in `ats-api`.

use ats_core::ai::BoxFuture;
use ats_core::extensions::compliance::{
    ComplianceDocument, ComplianceError, ComplianceExportRequest, ComplianceExporter, Pack,
};
use ats_core::privacy::ai_audit::{AiAuditEntry, ChainReport};
use ats_core::privacy::reports::{self, DpoData, EuAiActData, Window};
use ats_core::repo::reports::{
    AdherenceRow, ConsentTotalsRow, ErasureEventRow, InventoryRow, RegisterRow,
};
use ats_core::tenancy::TenantTx;
use jiff::Timestamp;
use serde_json::{Value, json};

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
            let body = match pack {
                Pack::Dpo => dpo_sections(&reports::dpo(tx, window, now).await?, now),
                Pack::EuAiAct => {
                    eu_ai_act_sections(&reports::eu_ai_act(tx, window, now, verification).await?)
                }
            };
            Ok(ComplianceDocument(envelope(pack, window, now, body)))
        })
    }
}

const FORMAT_VERSION: u32 = 1;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The keys every pack shares, followed by the pack's own sections.
fn envelope(pack: Pack, window: Window, now: Timestamp, sections: Value) -> Value {
    let mut document = json!({
        "pack": pack.as_str(),
        "format_version": FORMAT_VERSION,
        "generated_at": now.to_string(),
        "period": {
            "from": window.from.to_string(),
            "to": window.to.to_string(),
            "business_unit_id": window.unit.map(|unit| unit.as_uuid()),
        },
        "notes": notes(pack),
    });
    if let (Some(target), Value::Object(sections)) = (document.as_object_mut(), sections) {
        target.extend(sections);
    }
    document
}

fn notes(pack: Pack) -> Vec<&'static str> {
    let mut notes = vec![
        "The period starts at `from` and ends before `to`.",
        "No candidate's name, email, phone, or free text is in this document: a candidate appears by ID only.",
    ];
    if pack == Pack::EuAiAct {
        notes.push(
            "`input_digest_comparison_only` is for comparison only: the inputs are not stored, so it cannot be recomputed from Talvoro's data and it is not proof of what was sent to the provider. Chain verification never checks it.",
        );
        notes.push(
            "Keep each export: `chain_verification.head` is an outside copy of the chain head at `generated_at`.",
        );
    }
    notes
}

fn dpo_sections(data: &DpoData, now: Timestamp) -> Value {
    json!({
        "privacy_requests": {
            "register": data.requests.items.iter().map(|row| request(row, now)).collect::<Vec<_>>(),
            "register_truncated": data.requests.truncated,
            "deadline_adherence": data.adherence.iter().map(adherence).collect::<Vec<_>>(),
        },
        "consent_ledger": data.consents.iter().map(consent_totals).collect::<Vec<_>>(),
        "erasures": {
            "counts": data
                .erasures
                .counts
                .iter()
                .map(|(action, total)| json!({ "action": action, "total": total }))
                .collect::<Vec<_>>(),
            "events": data.erasures.events.items.iter().map(erasure).collect::<Vec<_>>(),
            "events_truncated": data.erasures.events.truncated,
        },
        "retention_settings": data
            .retention
            .iter()
            .map(|unit| json!({
                "business_unit_id": unit.business_unit_id.as_uuid(),
                "country_code": unit.country_code,
                "archived": unit.archived,
                "own_days": unit.own_days,
                "pack_default_days": unit.default_days,
                "pack_min_days": unit.min_days,
                "pack_max_days": unit.max_days,
                "legal_hold_days": unit.legal_hold_days,
                "effective_days": unit.effective_days,
            }))
            .collect::<Vec<_>>(),
    })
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

fn request(row: &RegisterRow, now: Timestamp) -> Value {
    json!({
        "id": row.id,
        "business_unit_id": row.business_unit_id,
        "candidate_id": row.candidate_id,
        "kind": row.kind,
        "status": row.status,
        "resolution": row.resolution,
        "requested_by": row.requested_by,
        "ai_audit_entry_id": row.ai_audit_entry_id,
        "created_at": row.created_at.to_string(),
        "due_at": row.due_at.to_string(),
        "completed_at": row.completed_at.map(|at| at.to_string()),
        "deadline_status": deadline_status(row, now),
    })
}

fn adherence(row: &AdherenceRow) -> Value {
    json!({
        "kind": row.kind,
        "total": row.total,
        "resolved_on_time": row.resolved_on_time,
        "resolved_late": row.resolved_late,
        "unresolved_overdue": row.unresolved_overdue,
        "unresolved_within_deadline": row.unresolved_within_deadline,
    })
}

fn consent_totals(row: &ConsentTotalsRow) -> Value {
    json!({
        "purpose": row.purpose,
        "notice_pack_id": row.notice_pack_id,
        "notice_version": row.notice_version,
        "granted": row.granted,
        "withdrawn": row.withdrawn,
        "expired": row.expired,
    })
}

fn erasure(row: &ErasureEventRow) -> Value {
    json!({
        "audit_entry_id": row.audit_entry_id,
        "action": row.action,
        "business_unit_id": row.business_unit_id,
        "candidate_id": row.candidate_id,
        "request_id": row.request_id,
        "objects": row.objects,
        "occurred_at": row.occurred_at.to_string(),
    })
}

fn eu_ai_act_sections(data: &EuAiActData) -> Value {
    json!({
        "chain_verification": chain(&data.chain),
        "ai_audit_log": {
            "entries_total": data.entries_total,
            "entries_truncated": data.entries.truncated,
            "entries": data.entries.items.iter().map(log_entry).collect::<Vec<_>>(),
        },
        "inventory": data.inventory.iter().map(inventory).collect::<Vec<_>>(),
        "human_review": {
            "evaluations": data.review.evaluations,
            "with_review_request": data.review.with_review_request,
            "share_basis_points": data.review.share_basis_points,
            "outcomes": data
                .review
                .outcomes
                .iter()
                .map(|row| json!({
                    "status": row.status,
                    "resolution": row.resolution,
                    "total": row.total,
                }))
                .collect::<Vec<_>>(),
        },
        "ai_notice_versions": data.ai_notice_versions.iter().map(consent_totals).collect::<Vec<_>>(),
    })
}

fn chain(report: &ChainReport) -> Value {
    json!({
        "verified": report.verified,
        "entries": report.entries,
        "erased_entries": report.erased_entries,
        "head": {
            "chain_seq": report.head.chain_seq,
            "row_hash": hex(&report.head.row_hash),
        },
        "first_broken_entry_id": report.first_broken_entry_id,
        "broken_reason": report.broken_reason.map(|reason| reason.as_str()),
    })
}

fn log_entry(entry: &AiAuditEntry) -> Value {
    json!({
        "id": entry.id.as_uuid(),
        "business_unit_id": entry.business_unit_id.as_uuid(),
        "candidate_id": entry.candidate_id.as_uuid(),
        "purpose": entry.purpose.map(|purpose| purpose.as_str()),
        "consent_id": entry.consent_id.as_uuid(),
        "feature": entry.feature,
        "llm_purpose": entry.llm_purpose,
        "provider": entry.provider,
        "model": entry.model,
        "prompt_version": entry.prompt_version,
        "weights": entry
            .weights
            .criteria
            .iter()
            .map(|criterion| json!({ "name": criterion.name, "weight": criterion.weight }))
            .collect::<Vec<_>>(),
        "input_digest_comparison_only": hex(&entry.input_digest),
        "payload_digest": hex(&entry.payload_digest),
        "usage_record_id": entry.usage_record_id,
        "request_id": Some(&entry.request_id).filter(|id| !id.is_empty()),
        "occurred_at": entry.occurred_at.to_string(),
        "chain_version": entry.chain_version,
        "chain_seq": entry.chain_seq,
        "prev_hash": hex(&entry.prev_hash),
        "row_hash": hex(&entry.row_hash),
        "payload_erased": !entry.has_payload,
    })
}

fn inventory(row: &InventoryRow) -> Value {
    json!({
        "feature": row.feature,
        "llm_purpose": row.llm_purpose,
        "provider": row.provider,
        "model": row.model,
        "prompt_version": row.prompt_version,
        "evaluations": row.evaluations,
        "first_used": row.first_used.to_string(),
        "last_used": row.last_used.to_string(),
    })
}
