//! Registry for candidate data export and erasure (ADR 0004 §7). Candidate data stays in the
//! Community core. Every provider uses the same tenant transaction and candidate reference.

use std::time::Duration;

use jiff::Timestamp;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::ai::Clock;
use crate::candidates::identity::{DigestKeys, ProofKind};
use crate::db::DbError;
use crate::fast_apply::ExportCompleteness;
use crate::ids::{BusinessUnitId, CandidateId, OrganizationId};
use crate::privacy::ExportAudience;
use crate::privacy::ai_audit::Weights;
use crate::privacy::audit::{Actor, AuditEvent, TraceId};
use crate::privacy::requests::{self, PrivacyRequest, RequestKind, RequestStatus, RequestedBy};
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
    pub keys: &'a DigestKeys,
    /// Signs the download URLs of the candidate's files. `None` when storage is not
    /// configured, and then a candidate with a stored file cannot be exported.
    pub store: Option<&'a dyn ObjectStore>,
    /// Read again under the candidate lock to check a portal session's expiry.
    pub clock: &'a dyn Clock,
    /// The share grant whose holder staff identified (offers spec §7.16). `None` lists no
    /// record made through a shared link, and the portal export is always `None`.
    pub share_grant: Option<Uuid>,
}

/// How long a file link of an export works.
const FILE_LINK: Duration = Duration::from_secs(60 * 60);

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
    // Before the applications its rows refer to.
    &crate::fast_apply::privacy::PROVIDER,
    &Applications,
    &crate::scorecards::PROVIDER,
];

/// Which request an export completes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFor {
    /// A new request, stored as completed.
    NewRequest,
    /// An export request that is `open` (staff released it, or the candidate confirmed it).
    Request(Uuid),
}

/// Assembles the versioned document and records the completed request and audit entry in the
/// same transaction. Locking the candidate first keeps the export ordered against erasure,
/// consent changes, and review updates.
#[allow(clippy::too_many_arguments)]
pub async fn export(
    tx: &mut TenantTx,
    reference: &CandidateRef,
    audience: &ExportAudience,
    requester: RequestedBy,
    actor: Actor,
    target: ExportFor,
    trace_id: Option<TraceId>,
    context: &ExportContext<'_>,
) -> Result<Value, PrivacyError> {
    let matched = match audience {
        ExportAudience::Candidate(principal) => {
            principal.organization_id() == tx.organization_id()
                && principal.business_unit_id == reference.business_unit_id
                && principal.candidate_id == reference.candidate_id
                && requester == RequestedBy::Candidate
                && actor == Actor::Candidate(reference.candidate_id)
        }
        ExportAudience::Staff(principal) => {
            principal.organization_id() == tx.organization_id()
                && requester == RequestedBy::Staff
                && actor == Actor::User(principal.user_id())
        }
    };
    if !matched {
        return Err(PrivacyError::NotFound);
    }
    let unit = reference.business_unit_id;
    let candidate = repo::candidates::get_for_update(tx, unit, reference.candidate_id)
        .await?
        .ok_or(PrivacyError::NotFound)?;
    if candidate.is_anonymized() {
        return Err(PrivacyError::Anonymized);
    }
    let current = CurrentKeys::of(
        context.keys,
        tx.organization_id(),
        candidate.email.as_deref(),
        candidate.phone.as_deref(),
    );
    if let ExportAudience::Candidate(principal) = audience {
        // The session was authenticated in an earlier transaction: under the candidate lock,
        // it must still exist, be unexpired, and prove a key the candidate holds.
        let proven = repo::portal::session_proof(
            tx,
            unit,
            candidate.id,
            principal.session_id,
            context.clock.now(),
        )
        .await?;
        if !proven.is_some_and(|(kind, digest)| {
            current
                .of_kind(kind)
                .is_some_and(|current| current[..] == digest[..])
        }) {
            return Err(PrivacyError::NotFound);
        }
    }
    let country = repo::business_units::country_code(tx, unit)
        .await?
        .ok_or(PrivacyError::NotFound)?;
    let binding = crate::offers::contact_binding(context.keys, tx.organization_id(), &candidate);
    let kind = RequestKind::Export;
    let now = reference.at;
    if let ExportFor::Request(id) = target {
        let existing = repo::privacy_requests::find_for_update(tx, unit, id)
            .await?
            .filter(|request| {
                request.candidate_id == reference.candidate_id && request.kind == kind
            })
            .ok_or(PrivacyError::NotFound)?;
        if existing.status == RequestStatus::AwaitingIdentityCheck {
            return Err(PrivacyError::IdentityCheckPending);
        }
        let completed = repo::privacy_requests::complete_export(tx, unit, id, now)
            .await?
            .ok_or(PrivacyError::NotFound)?;
        completed
            .audit(
                tx,
                actor,
                AuditEvent::ExportGenerated {
                    request_id: completed.id,
                },
                trace_id,
                now,
            )
            .await?;
        return complete(
            tx,
            reference,
            audience,
            &current,
            &binding,
            context,
            completed.id,
        )
        .await;
    }
    let request = PrivacyRequest {
        id: Uuid::new_v4(),
        business_unit_id: unit,
        candidate_id: reference.candidate_id,
        kind,
        status: RequestStatus::Completed,
        ai_audit_entry_id: None,
        message: None,
        resolution: None,
        response: None,
        resolved_by: None,
        requested_by: requester,
        due_at: kind.deadline(now, requests::deadlines(&country, candidate.country)?),
        execute_after: None,
        created_at: now,
        completed_at: Some(now),
        intake: crate::privacy::requests::Intake::default(),
        completeness: None,
    };
    repo::privacy_requests::insert(tx, &request).await?;
    request
        .audit(
            tx,
            actor,
            AuditEvent::ExportGenerated {
                request_id: request.id,
            },
            trace_id,
            now,
        )
        .await?;
    complete(
        tx, reference, audience, &current, &binding, context, request.id,
    )
    .await
}

/// Assembles the document and records on its request whether it left anything out.
async fn complete(
    tx: &mut TenantTx,
    reference: &CandidateRef,
    audience: &ExportAudience,
    current: &CurrentKeys,
    binding: &str,
    context: &ExportContext<'_>,
    request_id: Uuid,
) -> Result<Value, PrivacyError> {
    let recipient = Recipient {
        binding,
        share_grant: context.share_grant,
    };
    let mut document = assemble(tx, reference, audience, current, recipient).await?;
    sign_files(&mut document, context).await?;
    let omitted = document
        .entry("omitted")
        .or_insert_with(|| json!([]))
        .as_array()
        .is_some_and(|omitted| !omitted.is_empty());
    // Withheld offers are not listed in `omitted`, which would disclose how many there are.
    let withheld = document
        .get("offers_status")
        .is_some_and(|status| status == "partial");
    let completeness = if omitted || withheld {
        ExportCompleteness::Partial
    } else {
        ExportCompleteness::Complete
    };
    document.insert("status".into(), json!(completeness.as_str()));
    repo::privacy_requests::set_completeness(
        tx,
        reference.business_unit_id,
        request_id,
        completeness,
    )
    .await?;
    Ok(Value::Object(document))
}

/// Replaces the object key of each file with a signed URL.
async fn sign_files(
    document: &mut ExportSection,
    context: &ExportContext<'_>,
) -> Result<(), DbError> {
    let files = document.entry("files").or_insert_with(|| json!([]));
    for file in files.as_array_mut().into_iter().flatten() {
        let Some(file) = file.as_object_mut() else {
            continue;
        };
        let Some(Value::String(key)) = file.remove("object_key") else {
            continue;
        };
        let key = ObjectKey::parse(&key)
            .map_err(|_| DbError::Query("a stored file has an invalid object key".into()))?;
        let store = context
            .store
            .ok_or_else(|| DbError::Query("no object store to sign an export's files".into()))?;
        let signed = store
            .signed_download_url(&key, FILE_LINK)
            .await
            .map_err(|error| DbError::Query(Box::new(error)))?;
        file.insert("url".into(), json!(signed.url));
        file.insert("expires_at".into(), json!(signed.expires_at.to_string()));
    }
    Ok(())
}

async fn assemble(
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
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(async move {
            let filter = repo::privacy_requests::Filter {
                unit: Some(reference.business_unit_id),
                candidate: Some(reference.candidate_id),
                ..Default::default()
            };
            // The answer itself stays on the candidate-authenticated request endpoint.
            let requests: Vec<_> = repo::privacy_requests::list(tx, filter, reference.at)
                .await?
                .into_iter()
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
            Ok(Map::from_iter([("requests".into(), json!(requests))]))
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
        tx: &'a mut TenantTx,
        reference: &'a CandidateRef,
        _audience: &'a ExportAudience,
        current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(async move {
            let previous =
                crate::resumes::privacy::previous_address_entries(tx, reference, current).await?;
            let mut omitted = 0_u64;
            let evaluations = repo::ai_audit::export_evaluations(
                tx,
                reference.business_unit_id,
                reference.candidate_id,
            )
            .await?
            .into_iter()
            .filter(|(row, _)| {
                let kept = !previous.contains(&row.id);
                omitted += u64::from(!kept);
                kept
            })
            .map(|(row, outcome)| {
                let mut evaluation = json!({
                    "id": row.id,
                    "purpose": row.purpose,
                    "consent_id": row.consent_id,
                    "feature": row.feature,
                    "provider": row.provider,
                    "model": row.model,
                    "prompt_version": row.prompt_version,
                    "weights": Weights::from_stored(&row.weights),
                    "occurred_at": repo::from_micros(row.occurred_at_micros).to_string(),
                });
                if let Some(outcome) = outcome {
                    evaluation["outcome"] = serde_json::from_str(&outcome)
                        .map_err(|_| DbError::Query("invalid stored AI outcome".into()))?;
                }
                Ok(evaluation)
            })
            .collect::<Result<Vec<_>, DbError>>()?;
            let mut section = Map::from_iter([("ai_evaluations".into(), json!(evaluations))]);
            if omitted > 0 {
                section.insert(
                    "omitted".into(),
                    json!([crate::resumes::privacy::omission(
                        "ai_audit_entries",
                        omitted
                    )]),
                );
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
            repo::ai_audit::erase_payloads(tx, reference.business_unit_id, reference.candidate_id)
                .await?;
            Ok(Vec::new())
        })
    }
}

struct PortalSignIn;

impl CandidateDataProvider for PortalSignIn {
    fn tables(&self) -> &'static [&'static str] {
        &["portal_links", "portal_sessions"]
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
