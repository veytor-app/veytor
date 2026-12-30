//! Registry for candidate data export and erasure (ADR 0004 §7). Candidate data stays in the
//! Community core. Every provider uses the same tenant transaction and candidate reference.

use jiff::Timestamp;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::ai::Clock;
use crate::candidates::identity::{DigestKeys, ProofKind};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, OrganizationId};
use crate::portal::email_intents;
use crate::privacy::ExportAudience;
use crate::privacy::audit::{Actor, AuditEvent};
use crate::repo;
use crate::storage::{BoxFuture, ObjectKey, ObjectStore};
use crate::tenancy::TenantTx;

#[derive(Debug, Clone, Copy)]
pub struct CandidateRef {
    pub business_unit_id: BusinessUnitId,
    pub candidate_id: CandidateId,
    /// The operation's time from the application's clock.
    pub at: Timestamp,
}

#[derive(Debug, thiserror::Error)]
pub enum PrivacyError {
    #[error("candidate not found")]
    NotFound,
    #[error("candidate anonymized")]
    Anonymized,
    /// The request waits for an identity check that nobody recorded yet.
    #[error("the request waits for an identity check")]
    IdentityCheckPending,
    #[error(transparent)]
    Database(#[from] DbError),
}

/// The proof-key digests of the keys the locked candidate holds now, read before any provider
/// changes them.
#[derive(Debug, Clone, Copy, Default)]
pub struct CurrentKeys {
    pub email: Option<[u8; 32]>,
    pub phone: Option<[u8; 32]>,
    pub(crate) outreach_email: Option<[u8; 32]>,
    pub(crate) outreach_phone: Option<[u8; 32]>,
}

impl CurrentKeys {
    pub(crate) fn of(
        keys: &DigestKeys,
        organization: OrganizationId,
        email: Option<&str>,
        phone: Option<&str>,
    ) -> Self {
        let digest =
            |kind, value: &str| keys.proof_key_digest(organization, kind, value).to_array();
        Self {
            email: email.map(|email| digest(ProofKind::Email, email)),
            phone: phone.map(|phone| digest(ProofKind::Phone, phone)),
            ..Self::default()
        }
    }

    pub(crate) fn of_kind(&self, kind: ProofKind) -> Option<[u8; 32]> {
        match kind {
            ProofKind::Email => self.email,
            ProofKind::Phone => self.phone,
        }
    }
}

/// What an export needs beyond its transaction.
pub struct ExportContext<'a> {
    pub screening_hash_key: Option<&'a crate::messaging::hash_key::HashKey>,
    pub keys: &'a DigestKeys,
    /// Signs the download URLs of the candidate's files. `None` when storage is not
    /// configured, and then a candidate with a stored file cannot be exported.
    pub store: Option<&'a dyn ObjectStore>,
    /// Read again under the candidate lock to check a portal session's expiry.
    pub clock: &'a dyn Clock,
    /// Whether the license grants `white_label_rpo`, which decides what a staff membership
    /// still gives.
    pub white_label_rpo: bool,
    /// The share grant whose holder staff identified (offers spec §7.16). `None` lists no
    /// record made through a shared link, and the portal export is always `None`.
    pub share_grant: Option<Uuid>,
}

/// Whose records an export may list, for a provider that lists them by who made them.
#[derive(Debug, Clone, Copy)]
pub struct Recipient<'a> {
    /// The candidate's current contact binding (offers spec §7.16).
    pub binding: &'a str,
    /// [`ExportContext::share_grant`].
    pub share_grant: Option<Uuid>,
}

/// The named fields a provider writes into the versioned document.
pub type ExportSection = Map<String, Value>;

pub trait CandidateDataProvider: Send + Sync {
    /// Tables the provider owns that have a candidate ID, or whose rows it erases.
    fn tables(&self) -> &'static [&'static str];

    fn export<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        audience: &'a ExportAudience,
        current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>>;

    /// [`Self::export`] with the recipient (offers spec §7.16), for a provider whose records are
    /// listed only under the address or the share they were made under.
    fn export_bound<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        audience: &'a ExportAudience,
        current: &'a CurrentKeys,
        _recipient: Recipient<'a>,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        self.export(tx, candidate, audience, current)
    }

    /// Removes personal data. The caller has already locked the candidate and opened the
    /// transaction that will store the erasure receipt and queue deletion of the returned keys.
    fn erase<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>>;
}

pub const PROVIDERS: &[&dyn CandidateDataProvider] = &[
    &Candidates,
    &Requests,
    &AiAudit,
    &PortalSignIn,
    &IdentityProofs,
    // Before the resume parses its profiles are built from.
    &crate::talent::privacy::PROVIDER,
    // Before the documents and applications its rows refer to.
    &crate::resumes::privacy::PROVIDER,
    &crate::messaging::candidate_data::PROVIDER,
    &crate::offers::privacy::PROVIDER,
    &crate::scheduling::booking::privacy::PROVIDER,
    // Before the applications its rows refer to.
    &crate::imports::privacy::PROVIDER,
    // Before the applications its rows refer to.
    &crate::fast_apply::privacy::PROVIDER,
    &Outreach,
    &Applications,
    &crate::scorecards::PROVIDER,
];

/// Every section of the document but `ai_evaluations`, which [`crate::privacy::export`] reads
/// page by page.
pub(crate) async fn assemble(
    tx: &mut TenantTx,
    reference: &CandidateRef,
    audience: &ExportAudience,
    current: &CurrentKeys,
    recipient: Recipient<'_>,
) -> Result<ExportSection, PrivacyError> {
    let mut document = Map::from_iter([
        ("format".into(), json!("talvoro.candidate-export")),
        ("version".into(), json!(1)),
        ("generated_at".into(), json!(reference.at.to_string())),
    ]);
    for provider in PROVIDERS {
        for (name, section) in provider
            .export_bound(tx, reference, audience, current, recipient)
            .await?
        {
            // Each provider says what it left out; the document lists them together.
            if name == "omitted"
                && let (Some(Value::Array(listed)), Value::Array(more)) =
                    (document.get_mut("omitted"), &section)
            {
                listed.extend(more.iter().cloned());
                continue;
            }
            if document.insert(name, section).is_some() {
                return Err(DbError::Query("duplicate candidate export section".into()).into());
            }
        }
    }
    Ok(document)
}

struct Candidates;

impl CandidateDataProvider for Candidates {
    fn tables(&self) -> &'static [&'static str] {
        // The notice outcome outbox holds only compliance audit metadata. It survives
        // anonymization so an already attempted notice can still be audited.
        &["candidates", "key_notice_outcomes"]
    }

    fn export<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        reference: &'a CandidateRef,
        _audience: &'a ExportAudience,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(async move {
            let unit = reference.business_unit_id;
            let id = reference.candidate_id;
            let candidate = repo::candidates::get(tx, unit, id)
                .await?
                .ok_or(PrivacyError::NotFound)?;
            let organization = repo::organizations::current(tx)
                .await?
                .ok_or(PrivacyError::NotFound)?;
            let controller = repo::business_units::get(tx, unit)
                .await?
                .ok_or(PrivacyError::NotFound)?;
            let consents: Vec<_> = repo::privacy_consents::export_ledger(tx, unit, id)
                .await?
                .into_iter()
                .map(|consent| {
                    json!({
                        "id": consent.id,
                        "purpose": consent.purpose.as_str(),
                        "action": consent.action.as_str(),
                        "notice": {
                            "pack": consent.notice.pack,
                            "version": consent.notice.version,
                            "locale": consent.notice.locale.as_str(),
                            "sha256": consent.notice.sha256,
                        },
                        "source": consent.source.as_str(),
                        "evidence_message_id": consent.evidence_message_id,
                        "expires_at": consent.expires_at.map(|at| at.to_string()),
                        "occurred_at": consent.occurred_at.to_string(),
                    })
                })
                .collect();
            Ok(Map::from_iter([
                (
                    "controller".into(),
                    json!({
                        "organization_name": organization.name,
                        "business_unit_name": controller.name,
                        "country_code": controller.country_code,
                        "privacy_contact_email": controller.privacy_contact_email,
                    }),
                ),
                (
                    "candidate".into(),
                    json!({
                        "id": id,
                        "business_unit_id": unit,
                        "full_name": candidate.full_name,
                        "email": candidate.email,
                        "phone": candidate.phone,
                        "linkedin_url": candidate.linkedin_url,
                        "postal_code": candidate.postal_code,
                        // The tax ID itself is never stored: the export says only that one is
                        // on file, and of which kind.
                        "tax_id": candidate.tax_id.as_ref().map(|tax_id| json!({
                            "kind": tax_id.kind,
                            "on_file": true,
                        })),
                        "country_code": candidate.country.map(|country| country.to_string()),
                        "locale": candidate.locale.as_str(),
                        "created_at": candidate.created_at.to_string(),
                        "last_activity_at": candidate.last_activity_at.to_string(),
                        "retention_until": candidate.retention_until.to_string(),
                    }),
                ),
                ("consents".into(), json!(consents)),
            ]))
        })
    }

    fn erase<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        reference: &'a CandidateRef,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        Box::pin(async move {
            repo::candidate_data::anonymize(
                tx,
                reference.business_unit_id,
                reference.candidate_id,
                reference.at,
            )
            .await?;
            Ok(Vec::new())
        })
    }
}

struct Outreach;

impl CandidateDataProvider for Outreach {
    fn tables(&self) -> &'static [&'static str] {
        &[
            "candidate_sourcing_profiles",
            "job_prospects",
            "outreach_enrollments",
            "outreach_messages",
            "outreach_candidate_opt_outs",
        ]
    }

    fn export<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        reference: &'a CandidateRef,
        _audience: &'a ExportAudience,
        current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(async move {
            let (data, omitted) = repo::outreach::export(
                tx,
                reference.business_unit_id,
                reference.candidate_id,
                current,
            )
            .await?;
            let mut section = Map::from_iter([("outreach".into(), data)]);
            if omitted > 0 {
                section.insert("omitted".into(), json!([{
                    "section": "outreach_messages", "reason": "previous_address", "count": omitted
                }]));
            }
            Ok(section)
        })
    }

    fn erase<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        reference: &'a CandidateRef,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        Box::pin(async move {
            repo::outreach::erase(
                tx,
                reference.business_unit_id,
                reference.candidate_id,
                reference.at,
            )
            .await?;
            Ok(Vec::new())
        })
    }
}

struct Applications;

impl CandidateDataProvider for Applications {
    fn tables(&self) -> &'static [&'static str] {
        &["applications", "stage_transitions", "stage_automation_runs"]
    }

    fn export<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        reference: &'a CandidateRef,
        _audience: &'a ExportAudience,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(async move {
            let rows = repo::candidate_data::application_history(
                tx,
                reference.business_unit_id,
                reference.candidate_id,
            )
            .await?;
            let applications: Vec<_> = rows
                .chunk_by(|left, right| left.id == right.id)
                .map(|rows| {
                    let history: Vec<_> = rows
                        .iter()
                        .filter_map(|row| {
                            let at = row.moved_at_micros?;
                            Some(json!({
                                "from_stage": row.from_stage,
                                "to_stage": row.to_stage,
                                "moved_at": repo::from_micros(at).to_string(),
                            }))
                        })
                        .collect();
                    json!({ "job_title": rows[0].job_title, "stage_history": history })
                })
                .collect();
            Ok(Map::from_iter([(
                "applications".into(),
                json!(applications),
            )]))
        })
    }

    fn erase<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        reference: &'a CandidateRef,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        Box::pin(async move {
            let runs = repo::stage_automation_runs::erase(
                tx,
                reference.business_unit_id,
                reference.candidate_id,
                reference.at,
            )
            .await?;
            for run in runs {
                repo::audit_logs::append(tx, &crate::privacy::audit::NewAuditEntry {
                    business_unit_id: Some(reference.business_unit_id),
                    actor: Actor::System,
                    subject: crate::privacy::audit::Subject::Candidate(reference.candidate_id),
                    event: AuditEvent::AutomationEmailSent {
                        run_id: run.id,
                        transition_id: run.transition_id,
                        automation_id: run.automation_id,
                        outcome: crate::privacy::audit::AutomationEmailOutcome::PossiblySentAfterErasure,
                    },
                    trace_id: None,
                    occurred_at: reference.at,
                }).await?;
            }
            // Every open board of the candidate's jobs refetches the erased cards (spec §7.10).
            crate::pipeline::events::record_candidates_changed(
                tx,
                reference.business_unit_id,
                reference.candidate_id,
            )
            .await?;
            Ok(Vec::new())
        })
    }
}

struct Requests;

impl CandidateDataProvider for Requests {
    fn tables(&self) -> &'static [&'static str] {
        &["privacy_requests"]
    }

    fn export<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        reference: &'a CandidateRef,
        _audience: &'a ExportAudience,
        current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(async move {
            let filter = repo::privacy_requests::Filter {
                unit: Some(reference.business_unit_id),
                candidate: Some(reference.candidate_id),
                ..Default::default()
            };
            let withheld =
                crate::resumes::privacy::withheld_requests(tx, reference, current).await?;
            // The answer itself stays on the candidate-authenticated request endpoint.
            let requests: Vec<_> = repo::privacy_requests::list(tx, filter, reference.at)
                .await?
                .into_iter()
                .filter(|request| !withheld.contains(&request.id))
                .map(|request| {
                    json!({
                        "id": request.id,
                        "kind": request.kind.as_str(),
                        "status": request.status.as_str(),
                        "ai_audit_entry_id": request.ai_audit_entry_id,
                        "message": request.message,
                        "resolution": request.resolution.map(|resolution| resolution.as_str()),
                        "has_response": request.response.is_some(),
                        "requested_by": request.requested_by.as_str(),
                        "created_at": request.created_at.to_string(),
                        "due_at": request.due_at.to_string(),
                        "completed_at": request.completed_at.map(|at| at.to_string()),
                        "execute_after": request.execute_after.map(|at| at.to_string()),
                    })
                })
                .collect();
            let mut section = Map::from_iter([("requests".into(), json!(requests))]);
            if !withheld.is_empty() {
                let omitted =
                    crate::resumes::privacy::omission("privacy_requests", withheld.len() as u64);
                section.insert("omitted".into(), json!([omitted]));
            }
            Ok(section)
        })
    }

    fn erase<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        reference: &'a CandidateRef,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        Box::pin(async move {
            repo::privacy_requests::erase_text(
                tx,
                reference.business_unit_id,
                reference.candidate_id,
            )
            .await?;
            Ok(Vec::new())
        })
    }
}

struct AiAudit;

impl CandidateDataProvider for AiAudit {
    fn tables(&self) -> &'static [&'static str] {
        &["ai_scoring_audit_logs", "ai_audit_payloads"]
    }

    fn export<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _candidate: &'a CandidateRef,
        _audience: &'a ExportAudience,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        // The history has no bound: the export streams it (`privacy::export`).
        Box::pin(async { Ok(Map::new()) })
    }

    fn erase<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        reference: &'a CandidateRef,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        Box::pin(async move {
            repo::ai_audit::erase_payloads(tx, reference.business_unit_id, reference.candidate_id)
                .await?;
            Ok(Vec::new())
        })
    }
}

struct PortalSignIn;

impl CandidateDataProvider for PortalSignIn {
    fn tables(&self) -> &'static [&'static str] {
        &["portal_email_intents", "portal_links", "portal_sessions"]
    }

    fn export<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _candidate: &'a CandidateRef,
        _audience: &'a ExportAudience,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        // Sign-in credentials and their hashes have no place in a candidate export.
        Box::pin(async { Ok(Map::new()) })
    }

    fn erase<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        reference: &'a CandidateRef,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        Box::pin(async move {
            repo::portal::revoke_sign_in(tx, reference.business_unit_id, reference.candidate_id)
                .await?;
            email_intents::forget_candidate(tx, reference.business_unit_id, reference.candidate_id)
                .await?;
            Ok(Vec::new())
        })
    }
}

/// The proofs of control that name one candidate (ADR 0010 section 5): none of them belongs in an
/// export, and erasure deletes them by `candidate_id` only.
struct IdentityProofs;

impl CandidateDataProvider for IdentityProofs {
    fn tables(&self) -> &'static [&'static str] {
        &[
            "identity_challenges",
            "identity_delivery_holders",
            "identity_evidence_links",
            "identity_selections",
            "privacy_notices",
        ]
    }

    fn export<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _candidate: &'a CandidateRef,
        _audience: &'a ExportAudience,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(async { Ok(Map::new()) })
    }

    fn erase<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        reference: &'a CandidateRef,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        Box::pin(async move {
            repo::portal::erase_identity_proofs(
                tx,
                reference.business_unit_id,
                reference.candidate_id,
            )
            .await?;
            Ok(Vec::new())
        })
    }
}
