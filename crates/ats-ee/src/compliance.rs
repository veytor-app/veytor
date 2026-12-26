//! The Enterprise compliance export packs (consent and privacy spec §7.9; ADR 0004 §8).
//!
//! The exporter writes each section from Community report data one row at a time. It runs
//! no SQL and candidates appear by ID only.

mod spool;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ats_api::routes::compliance_exports::document::{
    ChainHead, ChainVerification, ComplianceAiAuditEntry, ConsentTotals, CriterionWeight,
    DeadlineAdherence, ErasureCount, ErasureEvent, ExportMetadata, ExportPeriod, InventoryItem,
    PrivacyRequest, RetentionSetting, ReviewOutcome,
};
use ats_core::ai::BoxFuture;
use ats_core::extensions::compliance::{
    ComplianceDocument, ComplianceError, ComplianceExportRequest, ComplianceExporter, Pack,
    PreparedComplianceExport,
};
use ats_core::ids::OrganizationId;
use ats_core::privacy::ai_audit::AiAuditEntry;
use ats_core::privacy::reports::{self, Verification, Window};
use ats_core::repo::reports::{ConsentTotalsRow, RegisterRow};
use ats_core::tenancy::TenantTx;
use futures_util::{Stream, StreamExt, TryStreamExt};
use jiff::Timestamp;
use serde::Serialize;
use spool::{ExportWriter, Volume};

/// The Enterprise exporter of the `dpo` and `eu_ai_act` packs.
#[derive(Debug, Clone, Default)]
pub struct EnterpriseExporter {
    volume: Option<Arc<Volume>>,
    /// The variables that are missing or invalid, when they left the server without a volume.
    unset: Vec<&'static str>,
}

impl EnterpriseExporter {
    /// Configure a dedicated volume and its aggregate budget for this server.
    pub fn new(directory: PathBuf, bytes: u64, download_timeout: Duration) -> Self {
        Self {
            volume: Some(Volume::new(directory, bytes, download_timeout)),
            unset: Vec::new(),
        }
    }

    pub(crate) fn from_env() -> Self {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Configure the volume from the `VEYTOR_COMPLIANCE_EXPORT_*` variables that `lookup` reads.
    /// A missing or invalid one leaves the exporter without a volume.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        const DIR: &str = "VEYTOR_COMPLIANCE_EXPORT_DIR";
        const MAX_BYTES: &str = "VEYTOR_COMPLIANCE_EXPORT_MAX_BYTES";
        const TIMEOUT_SECS: &str = "VEYTOR_COMPLIANCE_EXPORT_TIMEOUT_SECS";
        let var = |name| ats_core::config::lookup_var(&lookup, name);
        let directory = var(DIR)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute());
        let bytes = var(MAX_BYTES)
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|bytes| *bytes > 0);
        let seconds = var(TIMEOUT_SECS)
            .map_or(Some(300), |value| value.parse::<u32>().ok())
            .filter(|seconds| *seconds > 0);
        let unset = [
            (DIR, directory.is_none()),
            (MAX_BYTES, bytes.is_none()),
            (TIMEOUT_SECS, seconds.is_none()),
        ]
        .into_iter()
        .filter_map(|(name, unset)| unset.then_some(name))
        .collect();
        match (directory, bytes, seconds) {
            (Some(directory), Some(bytes), Some(seconds)) => {
                Self::new(directory, bytes, Duration::from_secs(u64::from(seconds)))
            }
            _ => Self {
                volume: None,
                unset,
            },
        }
    }
}

impl ComplianceExporter for EnterpriseExporter {
    fn log_startup_warnings(&self) {
        if !self.unset.is_empty() {
            tracing::warn!(
                variables = %self.unset.join(", "),
                "compliance export storage is not configured: exports answer 503 until these variables are set to valid values"
            );
        }
    }

    fn available(&self, _organization: OrganizationId, _now: Timestamp) -> bool {
        true
    }

    fn prepare(
        &self,
        request: ComplianceExportRequest,
    ) -> BoxFuture<'_, Result<Box<dyn PreparedComplianceExport + '_>, ComplianceError>> {
        Box::pin(async move {
            let volume = self.volume.clone().ok_or(ComplianceError::NotConfigured)?;
            let mut spool = ExportWriter::open(volume).await?;
            let meta = metadata(request.pack, request.window, request.now);
            spool.write_all(b"{\"pack\":").await?;
            write_json(&mut spool, &request.pack.as_str()).await?;
            spool.write_all(b",\"format_version\":").await?;
            write_json(&mut spool, &meta.format_version).await?;
            spool.write_all(b",\"generated_at\":").await?;
            write_json(&mut spool, &meta.generated_at).await?;
            spool.write_all(b",\"period\":").await?;
            write_json(&mut spool, &meta.period).await?;
            spool.write_all(b",\"notes\":").await?;
            write_json(&mut spool, &meta.notes).await?;
            // Write the prefix now to detect an unavailable volume or exhausted budget
            // before the route charges for chain verification.
            spool.flush().await?;
            Ok(Box::new(PreparedPack { spool, request }) as Box<dyn PreparedComplianceExport>)
        })
    }
}

struct PreparedPack {
    spool: ExportWriter,
    request: ComplianceExportRequest,
}

impl PreparedComplianceExport for PreparedPack {
    fn export<'a>(
        self: Box<Self>,
        tx: &'a mut TenantTx,
    ) -> BoxFuture<'a, Result<ComplianceDocument, ComplianceError>>
    where
        Self: 'a,
    {
        Box::pin(async move {
            let Self { mut spool, request } = *self;
            let ComplianceExportRequest {
                pack,
                window,
                now,
                verification,
            } = request;
            match pack {
                Pack::Dpo => dpo(&mut spool, tx, window, now).await?,
                Pack::EuAiAct => eu_ai_act(&mut spool, tx, window, now, verification).await?,
            }
            spool.write_all(b"}").await?;
            spool.finish().await
        })
    }
}

// Only a single serialized row is in memory here. The caller buffers small writes to disk.
async fn write_json(
    output: &mut ExportWriter,
    value: &impl Serialize,
) -> Result<(), ComplianceError> {
    output.write_all(&serde_json::to_vec(value)?).await?;
    Ok(())
}

async fn write_array<T, E>(
    output: &mut ExportWriter,
    rows: impl Stream<Item = Result<T, E>>,
) -> Result<usize, ComplianceError>
where
    T: Serialize,
    ComplianceError: From<E>,
{
    let mut rows = std::pin::pin!(rows);
    output.write_all(b"[").await?;
    let mut count = 0;
    while let Some(row) = rows.next().await {
        let row = row?;
        if count != 0 {
            output.write_all(b",").await?;
        }
        write_json(output, &row).await?;
        count += 1;
    }
    output.write_all(b"]").await?;
    Ok(count)
}

async fn dpo(
    output: &mut ExportWriter,
    tx: &mut TenantTx,
    window: Window,
    now: Timestamp,
) -> Result<(), ComplianceError> {
    output
        .write_all(b",\"privacy_requests\":{\"register\":")
        .await?;
    write_array(
        output,
        reports::request_register(window)
            .fetch(tx)
            .map_ok(|row| request(row, now)),
    )
    .await?;

    output.write_all(b",\"deadline_adherence\":").await?;
    write_array(
        output,
        reports::request_adherence(window, now)
            .fetch(tx)
            .map_ok(|row| DeadlineAdherence {
                kind: row.kind,
                total: row.total,
                resolved_on_time: row.resolved_on_time,
                resolved_late: row.resolved_late,
                unresolved_overdue: row.unresolved_overdue,
                unresolved_within_deadline: row.unresolved_within_deadline,
            }),
    )
    .await?;

    output.write_all(b"},\"consent_ledger\":").await?;
    write_array(
        output,
        reports::consent_totals(window)
            .fetch(tx)
            .map_ok(consent_totals),
    )
    .await?;

    output.write_all(b",\"erasures\":{\"counts\":").await?;
    write_array(
        output,
        reports::erasure_counts(window)
            .fetch(tx)
            .map_ok(|(action, total)| ErasureCount { action, total }),
    )
    .await?;
    output.write_all(b",\"events\":").await?;
    write_array(
        output,
        reports::erasure_events(window)
            .fetch(tx)
            .map_ok(|row| ErasureEvent {
                audit_entry_id: row.audit_entry_id,
                business_unit_id: row.business_unit_id,
                action: row.action,
                candidate_id: row.candidate_id,
                request_id: row.request_id,
                objects: row.objects,
                occurred_at: row.occurred_at.to_string(),
            }),
    )
    .await?;

    output.write_all(b"},\"retention_settings\":").await?;
    let settings = reports::retention_units(window.unit);
    let settings = settings
        .fetch(tx)
        .and_then(|row| std::future::ready(reports::retention_setting(row)));
    write_array(
        output,
        settings.map_ok(|unit| RetentionSetting {
            business_unit_id: unit.business_unit_id.as_uuid(),
            country_code: unit.country_code,
            archived: unit.archived,
            own_days: unit.own_days,
            pack_default_days: unit.default_days,
            pack_min_days: unit.min_days,
            pack_max_days: unit.max_days,
            legal_hold_days: unit.legal_hold_days,
            effective_days: unit.effective_days,
        }),
    )
    .await?;
    Ok(())
}

async fn eu_ai_act(
    output: &mut ExportWriter,
    tx: &mut TenantTx,
    window: Window,
    now: Timestamp,
    verification: Verification,
) -> Result<(), ComplianceError> {
    let chain = reports::verify_chain(tx, now, verification).await?;
    output.write_all(b",\"chain_verification\":").await?;
    write_json(
        output,
        &ChainVerification {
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
    )
    .await?;

    output.write_all(b",\"ai_audit_log\":{\"entries\":").await?;
    let count = write_array(
        output,
        reports::ai_log(window).fetch(tx).map_ok(audit_entry),
    )
    .await?;
    output.write_all(b",\"entries_total\":").await?;
    write_json(output, &count).await?;

    output.write_all(b"},\"inventory\":").await?;
    write_array(
        output,
        reports::ai_inventory(window)
            .fetch(tx)
            .map_ok(|row| InventoryItem {
                feature: row.feature,
                llm_purpose: row.llm_purpose,
                provider: row.provider,
                model: row.model,
                prompt_version: row.prompt_version,
                evaluations: row.evaluations,
                first_used: row.first_used.to_string(),
                last_used: row.last_used.to_string(),
            }),
    )
    .await?;

    let share = reports::ai_review_share(tx, window).await?;
    output
        .write_all(b",\"human_review\":{\"evaluations\":")
        .await?;
    write_json(output, &share.evaluations).await?;
    output.write_all(b",\"with_review_request\":").await?;
    write_json(output, &share.with_review_request).await?;
    output.write_all(b",\"share_basis_points\":").await?;
    write_json(
        output,
        &reports::share_basis_points(share.with_review_request, share.evaluations),
    )
    .await?;
    output.write_all(b",\"outcomes\":").await?;
    write_array(
        output,
        reports::ai_review_outcomes(window)
            .fetch(tx)
            .map_ok(|row| ReviewOutcome {
                status: row.status,
                resolution: row.resolution,
                total: row.total,
            }),
    )
    .await?;

    output.write_all(b"},\"ai_notice_versions\":").await?;
    write_array(
        output,
        reports::consent_totals(window)
            .fetch(tx)
            .try_filter(|row| std::future::ready(reports::is_ai_notice(row)))
            .map_ok(consent_totals),
    )
    .await?;
    Ok(())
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

fn audit_entry(entry: AiAuditEntry) -> ComplianceAiAuditEntry {
    ComplianceAiAuditEntry {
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
        talent_search: entry.weights.talent_search.map(Into::into),
        weights: entry
            .weights
            .criteria
            .into_iter()
            .map(|criterion| CriterionWeight {
                criterion_id: criterion.criterion_id,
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
    }
}
