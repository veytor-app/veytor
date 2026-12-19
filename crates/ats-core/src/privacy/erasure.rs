//! Right-to-erasure anonymization (consent and privacy spec §7.6; ADR 0004 §7).
//!
//! One function erases a candidate for every caller: the candidate through the portal, staff,
//! and the retention sweeper. It runs in the caller's [`TenantTx`] and locks the candidate's row
//! first (ADR 0004 §1), so racing erasures of one candidate produce one anonymization and one
//! receipt: at most one erasure request exists per candidate (a unique index), and a later call
//! returns that request's receipt.
//!
//! - **Under a legal hold** (`last_activity_at + legal_hold_days` is in the future) the request is
//!   recorded as `scheduled` until the hold ends, and every active consent is withdrawn at once.
//!   The sweeper erases on the date.
//! - **Otherwise** every registered [`CandidateDataProvider`] erases its data, active consents are
//!   withdrawn, each stored object the providers return is queued in `object_deletions`, due at
//!   once, the `privacy.delete_objects` job is enqueued in the same transaction, and the request
//!   is completed with `erasure.completed` (or `retention.anonymized` for the sweeper).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use jiff::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

use crate::candidates;
use crate::candidates::identity::DigestKeys;
use crate::country_packs::{CountryCode, Purpose};
use crate::db::DbError;
use crate::ids::{CandidateId, ConsentId, PortalSessionId, UserId};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::privacy::consents::{ConsentAction, ConsentRecord, next_occurred_at};
use crate::privacy::jobs::{self, DeleteObjects, DeleteObjectsJob};
use crate::privacy::registry::{CandidateDataProvider, CandidateRef, PROVIDERS, PrivacyError};
use crate::privacy::requests::{PrivacyRequest, RequestKind, RequestStatus, RequestedBy};
use crate::repo;
use crate::storage::ObjectKey;
use crate::tenancy::TenantTx;

/// Who asked for an erasure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Requester {
    /// The candidate, through a portal session. The withdrawals it writes carry the session's
    /// evidence, as the candidate's own withdrawals do.
    Candidate {
        session_id: PortalSessionId,
        evidence_message_id: String,
    },
    /// A staff user with `privacy.manage`.
    Staff(UserId),
    /// The retention sweeper, for a candidate whose retention ended.
    Retention,
}

impl Requester {
    fn requested_by(&self) -> RequestedBy {
        match self {
            Self::Candidate { .. } => RequestedBy::Candidate,
            Self::Staff(_) => RequestedBy::Staff,
            Self::Retention => RequestedBy::System,
        }
    }

    fn actor(&self, candidate: CandidateId) -> Actor {
        match self {
            Self::Candidate { .. } => Actor::Candidate(candidate),
            Self::Staff(user) => Actor::User(*user),
            Self::Retention => Actor::System,
        }
    }
}

/// Whether the erasure has happened or waits for the end of a legal hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErasureStatus {
    Completed,
    Scheduled,
}

impl ErasureStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Scheduled => "scheduled",
        }
    }
}

/// The erasure receipt (spec §7.6): what the candidate keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErasureReceipt {
    pub request_id: Uuid,
    pub status: ErasureStatus,
    /// When the personal data was erased. `None` while scheduled.
    pub erased_at: Option<Timestamp>,
    /// When a scheduled erasure runs: the end of the legal hold.
    pub execute_after: Option<Timestamp>,
}

impl ErasureReceipt {
    fn of(request: &PrivacyRequest) -> Result<Self, DbError> {
        let status = match request.status {
            RequestStatus::Completed => ErasureStatus::Completed,
            RequestStatus::Scheduled => ErasureStatus::Scheduled,
            RequestStatus::AwaitingIdentityCheck
            | RequestStatus::Open
            | RequestStatus::Rejected => {
                return Err(DbError::Query(
                    "an erasure request is neither scheduled nor completed".into(),
                ));
            }
        };
        Ok(Self {
            request_id: request.id,
            status,
            erased_at: request.completed_at,
            execute_after: request.execute_after,
        })
    }
}

/// Erases candidates: the registered providers and the queue of the object deletion job.
///
/// Cloning is cheap. The deletion job is built on first use; only its queue matters here, since
/// the workers run their own copy with the object store.
#[derive(Clone)]
pub struct Erasure {
    pool: PgPool,
    keys: DigestKeys,
    providers: &'static [&'static dyn CandidateDataProvider],
    deletions: Arc<Mutex<Option<DeleteObjectsJob>>>,
}

impl std::fmt::Debug for Erasure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Erasure")
            .field("providers", &self.providers.len())
            .finish_non_exhaustive()
    }
}

impl Erasure {
    /// Erasure through every registered provider, enqueueing on `pool`'s job queue.
    pub fn new(pool: PgPool, keys: DigestKeys) -> Self {
        Self::with_providers(pool, keys, PROVIDERS)
    }

    /// Erasure through `providers` instead of the registry, for tests that store objects.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_test_providers(
        pool: PgPool,
        providers: &'static [&'static dyn CandidateDataProvider],
    ) -> Self {
        Self::with_providers(pool, crate::testing::digest_keys(), providers)
    }

    fn with_providers(
        pool: PgPool,
        keys: DigestKeys,
        providers: &'static [&'static dyn CandidateDataProvider],
    ) -> Self {
        Self {
            pool,
            keys,
            providers,
            deletions: Arc::new(Mutex::new(None)),
        }
    }

    /// The keys the number locks of a batch are derived from.
    pub(crate) fn keys(&self) -> &DigestKeys {
        &self.keys
    }

    /// The pool this erasure enqueues on.
    pub(crate) fn pool(&self) -> &PgPool {
        &self.pool
    }

    async fn deletions(&self) -> Result<DeleteObjectsJob, DbError> {
        if let Some(job) = self.deletions.lock().expect("deletion job lock").clone() {
            return Ok(job);
        }
        let job = jobs::delete_objects_job(self.pool.clone(), None)
            .await
            .map_err(|error| DbError::Query(Box::new(error)))?;
        Ok(self
            .deletions
            .lock()
            .expect("deletion job lock")
            .get_or_insert(job)
            .clone())
    }

    /// Enqueues `privacy.delete_objects` for `request_id` in `tx`, so the job exists exactly when
    /// the transaction commits.
    pub(crate) async fn enqueue_deletion(
        &self,
        tx: &mut TenantTx,
        request_id: Uuid,
    ) -> Result<(), DbError> {
        let job = self.deletions().await?;
        let input = DeleteObjects {
            organization_id: tx.organization_id().as_uuid(),
            erasure_request_id: request_id,
        };
        job.enqueue_using(tx.conn(), &input)
            .await
            .map_err(|error| DbError::Query(Box::new(error)))?;
        Ok(())
    }

    /// Erases one candidate (spec §7.6), or returns the receipt of the erasure that already
    /// happened or is scheduled. Erasing an anonymized candidate that has no erasure request is
    /// [`PrivacyError::Anonymized`]; an unknown candidate is [`PrivacyError::NotFound`].
    pub async fn erase(
        &self,
        tx: &mut TenantTx,
        reference: &CandidateRef,
        requester: Requester,
        trace_id: Option<TraceId>,
    ) -> Result<ErasureReceipt, PrivacyError> {
        let unit = reference.business_unit_id;
        let now = reference.at;
        let candidate = repo::candidates::get_for_update(tx, unit, reference.candidate_id)
            .await?
            .ok_or(PrivacyError::NotFound)?;
        let mut pending = None;
        if let Some(request) =
            repo::privacy_requests::erasure_request(tx, unit, candidate.id).await?
        {
            match request.status {
                RequestStatus::AwaitingIdentityCheck | RequestStatus::Open => {
                    pending = Some(request);
                }
                _ => {
                    let due = request.status == RequestStatus::Scheduled
                        && request.execute_after.is_some_and(|after| after <= now);
                    if !due {
                        return Ok(ErasureReceipt::of(&request)?);
                    }
                    // The hold has ended: whoever comes first (the sweeper, or a repeated
                    // request) runs the scheduled erasure, on behalf of the system.
                    let completed = self
                        .execute(
                            tx,
                            reference,
                            &request,
                            &Requester::Retention,
                            candidate.phone.as_deref(),
                            trace_id,
                        )
                        .await?;
                    return Ok(ErasureReceipt::of(&completed)?);
                }
            }
        }
        if candidate.is_anonymized() {
            return Err(PrivacyError::Anonymized);
        }

        let country = repo::business_units::country_code(tx, unit)
            .await?
            .ok_or(PrivacyError::NotFound)?;
        let unit_country = CountryCode::parse(&country).ok_or_else(|| {
            DbError::Query("a business unit holds an unknown country code".into())
        })?;
        let profile = candidates::effective_profile(unit_country, candidate.country);
        let hold_until =
            candidates::retention_until(candidate.last_activity_at, profile.legal_hold_days);
        let scheduled = profile.legal_hold_days > 0 && hold_until > now;
        // A request the candidate filed in a phone session waits for an identity check. The
        // candidate's own email proof, or the retention sweeper, runs it; staff release it first.
        let pending = match pending {
            Some(request) if request.status == RequestStatus::AwaitingIdentityCheck => {
                match &requester {
                    Requester::Staff(_) => return Err(PrivacyError::IdentityCheckPending),
                    Requester::Retention => Some(request),
                    Requester::Candidate { .. } => Some(
                        repo::privacy_requests::release(
                            tx,
                            unit,
                            request.id,
                            repo::privacy_requests::Release {
                                via: crate::privacy::requests::IdentityConfirmedVia::EmailLink,
                                checked_by: None,
                                phone_revision: None,
                            },
                        )
                        .await?
                        .ok_or_else(|| {
                            DbError::Query("a waiting erasure changed under its lock".into())
                        })?,
                    ),
                }
            }
            other => other,
        };
        if let Some(request) = pending {
            let scheduled = !matches!(requester, Requester::Retention)
                && profile.legal_hold_days > 0
                && hold_until > now;
            if scheduled {
                let request =
                    repo::privacy_requests::schedule_erasure(tx, unit, request.id, hold_until)
                        .await?
                        .ok_or_else(|| {
                            DbError::Query("an open erasure changed under its lock".into())
                        })?;
                withdraw_active_consents(tx, reference, &requester, trace_id.clone()).await?;
                audit(
                    tx,
                    reference,
                    requester.actor(candidate.id),
                    AuditEvent::ErasureScheduled {
                        request_id: request.id,
                        execute_after: hold_until,
                    },
                    trace_id,
                )
                .await?;
                return Ok(ErasureReceipt::of(&request)?);
            }
            let completed = self
                .execute(
                    tx,
                    reference,
                    &request,
                    &requester,
                    candidate.phone.as_deref(),
                    trace_id,
                )
                .await?;
            return Ok(ErasureReceipt::of(&completed)?);
        }
        let request = PrivacyRequest {
            id: Uuid::new_v4(),
            business_unit_id: unit,
            candidate_id: candidate.id,
            kind: RequestKind::Erasure,
            status: if scheduled {
                RequestStatus::Scheduled
            } else {
                RequestStatus::Completed
            },
            ai_audit_entry_id: None,
            message: None,
            resolution: None,
            response: None,
            resolved_by: None,
            requested_by: requester.requested_by(),
            due_at: RequestKind::Erasure.deadline(now, profile.response_days),
            execute_after: scheduled.then_some(hold_until),
            created_at: now,
            completed_at: (!scheduled).then_some(now),
            intake: crate::privacy::requests::Intake::default(),
        };
        repo::privacy_requests::insert(tx, &request).await?;
        if scheduled {
            withdraw_active_consents(tx, reference, &requester, trace_id.clone()).await?;
            audit(
                tx,
                reference,
                requester.actor(candidate.id),
                AuditEvent::ErasureScheduled {
                    request_id: request.id,
                    execute_after: hold_until,
                },
                trace_id,
            )
            .await?;
            return Ok(ErasureReceipt::of(&request)?);
        }
        let completed = self
            .execute(
                tx,
                reference,
                &request,
                &requester,
                candidate.phone.as_deref(),
                trace_id,
            )
            .await?;
        Ok(ErasureReceipt::of(&completed)?)
    }

    /// Steps 2 to 5 of ADR 0004 §7 for a request that exists: the providers' erase, the
    /// withdrawals, the outbox and its job, and the completion with its audit row.
    async fn execute(
        &self,
        tx: &mut TenantTx,
        reference: &CandidateRef,
        request: &PrivacyRequest,
        requester: &Requester,
        phone: Option<&str>,
        trace_id: Option<TraceId>,
    ) -> Result<PrivacyRequest, PrivacyError> {
        // The candidate is already locked. Retention batches pre-acquire all their number
        // locks in ascending order, so this acquisition is reentrant in those transactions.
        repo::number_locks::lock(tx, &self.keys, phone).await?;
        let organization = tx.organization_id().as_uuid();
        let mut keys = BTreeSet::<ObjectKey>::new();
        for provider in self.providers {
            for key in provider.erase(tx, reference).await? {
                if !key.belongs_to(organization) {
                    return Err(DbError::Query(
                        "a candidate data provider returned another organization's object".into(),
                    )
                    .into());
                }
                keys.insert(key);
            }
        }
        withdraw_active_consents(tx, reference, requester, trace_id.clone()).await?;
        for key in &keys {
            repo::object_deletions::insert(tx, request.id, key, reference.at).await?;
        }
        if !keys.is_empty() {
            self.enqueue_deletion(tx, request.id).await?;
        }
        let request = if request.status == RequestStatus::Completed {
            request.clone()
        } else {
            repo::privacy_requests::complete_erasure(
                tx,
                reference.business_unit_id,
                request.id,
                reference.at,
            )
            .await?
            .ok_or_else(|| DbError::Query("a scheduled erasure changed under its lock".into()))?
        };
        let objects = keys.len() as u64;
        let event = match requester {
            Requester::Retention if request.requested_by == RequestedBy::System => {
                AuditEvent::RetentionAnonymized {
                    request_id: request.id,
                    objects,
                }
            }
            _ => AuditEvent::ErasureCompleted {
                request_id: request.id,
                objects,
            },
        };
        audit(
            tx,
            reference,
            requester.actor(reference.candidate_id),
            event,
            trace_id,
        )
        .await?;
        Ok(request)
    }
}

/// Writes a `withdrawn` row for every pair whose latest row is a grant that has not expired, with
/// the grant's notice and source (ADR 0004 §7 step 3). The caller holds the candidate's row.
async fn withdraw_active_consents(
    tx: &mut TenantTx,
    reference: &CandidateRef,
    requester: &Requester,
    trace_id: Option<TraceId>,
) -> Result<(), DbError> {
    let unit = reference.business_unit_id;
    let candidate = reference.candidate_id;
    let now = reference.at;
    let (session, evidence) = match requester {
        Requester::Candidate {
            session_id,
            evidence_message_id,
        } => (Some(*session_id), Some(evidence_message_id.clone())),
        Requester::Staff(_) | Requester::Retention => (None, None),
    };
    for purpose in Purpose::ALL {
        let Some(latest) = repo::privacy_consents::latest(tx, unit, candidate, purpose).await?
        else {
            continue;
        };
        let live = latest.action == ConsentAction::Granted
            && latest.expires_at.is_none_or(|expiry| expiry > now);
        if !live {
            continue;
        }
        let record = ConsentRecord {
            id: ConsentId::new(),
            business_unit_id: unit,
            candidate_id: candidate,
            purpose,
            action: ConsentAction::Withdrawn,
            notice: latest.notice.clone(),
            source: latest.source,
            evidence_message_id: evidence.clone(),
            expires_at: None,
            occurred_at: next_occurred_at(Some(latest.occurred_at), now),
        };
        repo::privacy_consents::append(tx, &record).await?;
        repo::audit_logs::append(
            tx,
            &NewAuditEntry {
                business_unit_id: Some(unit),
                actor: requester.actor(candidate),
                subject: Subject::Candidate(candidate),
                event: AuditEvent::ConsentWithdrawn {
                    purpose,
                    consent_id: record.id,
                    notice_version: record.notice.version,
                    portal_session_id: session,
                },
                trace_id: trace_id.clone(),
                occurred_at: record.occurred_at,
            },
        )
        .await?;
    }
    Ok(())
}

async fn audit(
    tx: &mut TenantTx,
    reference: &CandidateRef,
    actor: Actor,
    event: AuditEvent,
    trace_id: Option<TraceId>,
) -> Result<(), DbError> {
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(reference.business_unit_id),
            actor,
            subject: Subject::Candidate(reference.candidate_id),
            event,
            trace_id,
            occurred_at: reference.at,
        },
    )
    .await?;
    Ok(())
}
