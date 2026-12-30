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
//!   At the due date the first caller re-checks the hold under the same lock.
//! - **Otherwise** every registered [`CandidateDataProvider`] erases its data, active consents are
//!   withdrawn, each stored object the providers return is queued in `object_deletions`, due at
//!   once, the `privacy.delete_objects` job is enqueued in the same transaction, and the request
//!   is completed with `erasure.completed` (or `retention.anonymized` for the sweeper).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use jiff::Timestamp;
use sqlx::PgPool;
use underway::{Job, To};
use uuid::Uuid;

use crate::candidates;
use crate::candidates::identity::DigestKeys;
use crate::country_packs::{CountryCode, CountryPackRegistry, PrivacyProfile, Purpose};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, ConsentId, PortalSessionId, UserId};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::privacy::consents::{ConsentAction, ConsentRecord, ConsentSource, next_occurred_at};
use crate::privacy::jobs::{self, DeleteObjects, DeleteObjectsJob};
use crate::privacy::registry::{
    CandidateDataProvider, CandidateRef, CurrentKeys, PROVIDERS, PrivacyError,
};
use crate::privacy::requests::{PrivacyRequest, RequestKind, RequestStatus, RequestedBy};
use crate::queue::{CalendarSyncInput, CalendarSyncQueue as _};
use crate::queue::{PURGE_AI_DERIVED_QUEUE, PurgeAiDerivedInput, purge_retry_policy};
use crate::repo;
use crate::repo::candidates::Candidate;
use crate::scheduling::booking::{self, jobs::CalendarSyncProducer};
use crate::storage::ObjectKey;
use crate::tenancy::TenantTx;

fn active_hold_end(activity: Timestamp, days: u32, now: Timestamp) -> Option<Timestamp> {
    let end = candidates::retention_until(activity, days);
    (days > 0 && end > now).then_some(end)
}

/// Who asked for an erasure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Requester {
    /// The candidate, through a portal session. The withdrawals it writes carry the session's
    /// evidence, as the candidate's own withdrawals do, except those of a `screening` grant,
    /// which carry the grant's own.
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
    /// Earliest time to run a scheduled erasure, subject to a fresh hold check.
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
    pub(super) lock_timeout: std::time::Duration,
    screening_hash_key: Option<crate::messaging::hash_key::HashKey>,
    pool: PgPool,
    keys: DigestKeys,
    providers: &'static [&'static dyn CandidateDataProvider],
    profile: fn(CountryCode) -> PrivacyProfile,
    deletions: Arc<Mutex<Option<DeleteObjectsJob>>>,
    purges: Arc<Mutex<Option<PurgeJob>>>,
    calendar_syncs: Arc<Mutex<Option<CalendarSyncProducer>>>,
}

/// The producer of the purge of AI-derived resume data. Only the workers run that queue.
type PurgeJob = Job<PurgeAiDerivedInput, ()>;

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

    /// Use controlled country profiles for both scheduling and re-checking a hold.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_test_profiles(mut self, profile: fn(CountryCode) -> PrivacyProfile) -> Self {
        self.profile = profile;
        self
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
            screening_hash_key: None,
            lock_timeout: crate::config::DatabaseSettings::DEFAULT_LOCK_TIMEOUT,
            profile: CountryPackRegistry::privacy_profile,
            deletions: Arc::new(Mutex::new(None)),
            purges: Arc::new(Mutex::new(None)),
            calendar_syncs: Arc::default(),
        }
    }

    pub fn with_lock_timeout(mut self, lock_timeout: std::time::Duration) -> Self {
        self.lock_timeout = lock_timeout;
        self
    }

    pub fn with_screening_hash_key(
        mut self,
        key: Option<crate::messaging::hash_key::HashKey>,
    ) -> Self {
        self.screening_hash_key = key;
        self
    }

    /// The keys the number locks of a batch are derived from.
    pub(crate) fn keys(&self) -> &DigestKeys {
        &self.keys
    }

    /// The pool this erasure enqueues on.
    pub(crate) fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Builds the job producers of an erasure, once. Building one takes a connection of the
    /// pool, so every caller does it before it opens the transaction that enqueues.
    pub async fn prepare(&self) -> Result<(), DbError> {
        self.deletions().await?;
        self.purges().await?;
        self.calendar_syncs().await?;
        Ok(())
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

    async fn purges(&self) -> Result<PurgeJob, DbError> {
        if let Some(job) = self.purges.lock().expect("purge job lock").clone() {
            return Ok(job);
        }
        let job = Job::builder()
            .step(|_, _: PurgeAiDerivedInput| async move { To::done() })
            .retry_policy(purge_retry_policy())
            .name(PURGE_AI_DERIVED_QUEUE)
            .pool(self.pool.clone())
            .build()
            .await
            .map_err(|error| DbError::Query(Box::new(error)))?;
        Ok(self
            .purges
            .lock()
            .expect("purge job lock")
            .get_or_insert(job)
            .clone())
    }

    async fn calendar_syncs(&self) -> Result<CalendarSyncProducer, DbError> {
        if let Some(job) = self.calendar_syncs.lock().expect("sync job lock").clone() {
            return Ok(job);
        }
        let job = CalendarSyncProducer::build(self.pool.clone()).await?;
        Ok(self
            .calendar_syncs
            .lock()
            .expect("sync job lock")
            .get_or_insert(job)
            .clone())
    }

    /// Enqueues the calendar sync of every event whose purge the providers' erase started
    /// (interview scheduling spec §7.10).
    async fn enqueue_provider_purges(
        &self,
        tx: &mut TenantTx,
        candidate: &CandidateRef,
    ) -> Result<(), DbError> {
        let events = booking::privacy::pending_purges(tx, candidate).await?;
        if events.is_empty() {
            return Ok(());
        }
        let queue = self.calendar_syncs().await?;
        for event_id in events {
            let input = CalendarSyncInput {
                organization_id: tx.organization_id().as_uuid(),
                event_id,
            };
            queue.enqueue(tx.conn(), &input).await?;
        }
        Ok(())
    }

    /// Enqueues the purge of `candidate`'s AI-derived resume data in `tx` (resume matching spec
    /// §7.11).
    pub(crate) async fn enqueue_purge(
        &self,
        tx: &mut TenantTx,
        unit: BusinessUnitId,
        candidate: CandidateId,
    ) -> Result<(), DbError> {
        let job = self.purges().await?;
        let input = PurgeAiDerivedInput {
            organization_id: tx.organization_id().as_uuid(),
            business_unit_id: unit.as_uuid(),
            candidate_id: candidate.as_uuid(),
        };
        job.enqueue_using(tx.conn(), &input)
            .await
            .map_err(|error| DbError::Query(Box::new(error)))?;
        Ok(())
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
        self.erase_due(tx, reference, requester, trace_id, reference.at)
            .await
    }

    /// Recheck the scheduled date under the candidate lock. A concurrent deferral may
    /// have moved it past dispatch between batch selection and acquiring the lock.
    pub(super) async fn erase_due(
        &self,
        tx: &mut TenantTx,
        reference: &CandidateRef,
        requester: Requester,
        trace_id: Option<TraceId>,
        cutoff: Timestamp,
    ) -> Result<ErasureReceipt, PrivacyError> {
        let unit = reference.business_unit_id;
        let now = reference.at;
        let candidate = repo::candidates::get_for_update(tx, unit, reference.candidate_id)
            .await?
            .ok_or(PrivacyError::NotFound)?;
        let existing = repo::privacy_requests::erasure_request(tx, unit, candidate.id).await?;
        let (pending, existing) = match existing {
            Some(request)
                if matches!(
                    request.status,
                    RequestStatus::AwaitingIdentityCheck | RequestStatus::Open
                ) =>
            {
                (Some(request), None)
            }
            other => (None, other),
        };
        if let Some(request) = &existing {
            if request.status != RequestStatus::Scheduled
                || request.execute_after.is_none_or(|after| after > cutoff)
            {
                return Ok(ErasureReceipt::of(request)?);
            }
        } else if candidate.is_anonymized() {
            return Err(PrivacyError::Anonymized);
        }

        let country = repo::business_units::country_code(tx, unit)
            .await?
            .ok_or(PrivacyError::NotFound)?;
        let unit_country = CountryCode::parse(&country).ok_or_else(|| {
            DbError::Query("a business unit holds an unknown country code".into())
        })?;
        let profile =
            candidates::effective_profile_with(unit_country, candidate.country, self.profile);
        let hold = active_hold_end(candidate.last_activity_at, profile.legal_hold_days, now);
        if let Some(request) = existing {
            if let Some(hold_until) = hold {
                let moved =
                    repo::privacy_requests::defer_erasure(tx, unit, request.id, hold_until).await?;
                audit(
                    tx,
                    reference,
                    Actor::System,
                    AuditEvent::ErasureScheduled {
                        request_id: request.id,
                        execute_after: hold_until,
                        previous_execute_after: request.execute_after,
                    },
                    trace_id,
                )
                .await?;
                return Ok(ErasureReceipt::of(&moved)?);
            }
            // The hold has ended: whoever comes first (the sweeper, or a repeated request)
            // runs the scheduled erasure, on behalf of the system.
            let completed = self
                .execute(
                    tx,
                    reference,
                    &request,
                    &Requester::Retention,
                    &candidate,
                    trace_id,
                )
                .await?;
            return Ok(ErasureReceipt::of(&completed)?);
        }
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
            if let Some(hold_until) = hold {
                let request =
                    repo::privacy_requests::schedule_erasure(tx, unit, request.id, hold_until)
                        .await?
                        .ok_or_else(|| {
                            DbError::Query("an open erasure changed under its lock".into())
                        })?;
                note_phone_submissions(tx, reference, request.id).await?;
                self.withdraw_under_hold(tx, reference, &requester, trace_id.clone())
                    .await?;
                audit(
                    tx,
                    reference,
                    requester.actor(candidate.id),
                    AuditEvent::ErasureScheduled {
                        request_id: request.id,
                        execute_after: hold_until,
                        previous_execute_after: None,
                    },
                    trace_id,
                )
                .await?;
                return Ok(ErasureReceipt::of(&request)?);
            }
            let completed = self
                .execute(tx, reference, &request, &requester, &candidate, trace_id)
                .await?;
            return Ok(ErasureReceipt::of(&completed)?);
        }
        let request = PrivacyRequest {
            id: Uuid::new_v4(),
            business_unit_id: unit,
            candidate_id: candidate.id,
            kind: RequestKind::Erasure,
            status: if hold.is_some() {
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
            execute_after: hold,
            created_at: now,
            completed_at: hold.is_none().then_some(now),
            intake: crate::privacy::requests::Intake::default(),
            completeness: None,
        };
        repo::privacy_requests::insert(tx, &request).await?;
        if let Some(hold_until) = hold {
            note_phone_submissions(tx, reference, request.id).await?;
            self.withdraw_under_hold(tx, reference, &requester, trace_id.clone())
                .await?;
            audit(
                tx,
                reference,
                requester.actor(candidate.id),
                AuditEvent::ErasureScheduled {
                    request_id: request.id,
                    execute_after: hold_until,
                    previous_execute_after: None,
                },
                trace_id,
            )
            .await?;
            return Ok(ErasureReceipt::of(&request)?);
        }
        let completed = self
            .execute(tx, reference, &request, &requester, &candidate, trace_id)
            .await?;
        Ok(ErasureReceipt::of(&completed)?)
    }

    /// The withdrawals of an erasure that waits for a legal hold. The data stays until then,
    /// except what the `ai_scoring` consent covered: that is purged, and open boards read again,
    /// as after any withdrawal.
    async fn withdraw_under_hold(
        &self,
        tx: &mut TenantTx,
        reference: &CandidateRef,
        requester: &Requester,
        trace_id: Option<TraceId>,
    ) -> Result<(), PrivacyError> {
        let withdrawn = withdraw_active_consents(tx, reference, requester, trace_id).await?;
        if withdrawn.contains(&Purpose::AiScoring) {
            let (unit, candidate) = (reference.business_unit_id, reference.candidate_id);
            self.enqueue_purge(tx, unit, candidate).await?;
            crate::pipeline::events::record_candidates_changed(tx, unit, candidate).await?;
        }
        Ok(())
    }

    /// Steps 2 to 5 of ADR 0004 §7 for a request that exists: the providers' erase, the
    /// withdrawals, the outbox and its job, and the completion with its audit row.
    async fn execute(
        &self,
        tx: &mut TenantTx,
        reference: &CandidateRef,
        request: &PrivacyRequest,
        requester: &Requester,
        candidate: &Candidate,
        trace_id: Option<TraceId>,
    ) -> Result<PrivacyRequest, PrivacyError> {
        // The candidate is already locked. Retention batches pre-acquire all their number
        // locks in ascending order, so this acquisition is reentrant in those transactions.
        repo::number_locks::lock(tx, &self.keys, candidate.phone.as_deref()).await?;
        let organization = tx.organization_id().as_uuid();
        repo::outreach::lock_lifecycle(
            tx,
            reference.business_unit_id,
            reference.candidate_id,
            self.screening_hash_key.as_ref(),
            &[(candidate.email.as_deref(), candidate.phone.as_deref())],
            repo::outreach::LifecycleRows::History,
        )
        .await?;
        let current = CurrentKeys::of(
            &self.keys,
            tx.organization_id(),
            candidate.email.as_deref(),
            candidate.phone.as_deref(),
        );
        let mut keys = BTreeSet::<ObjectKey>::new();
        for provider in self.providers {
            for key in provider.erase(tx, reference, &current).await? {
                if !key.belongs_to(organization) {
                    return Err(DbError::Query(
                        "a candidate data provider returned another organization's object".into(),
                    )
                    .into());
                }
                keys.insert(key);
            }
        }
        self.enqueue_provider_purges(tx, reference).await?;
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
        note_phone_submissions(tx, reference, request.id).await?;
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

/// What every erasure says about the submissions it cannot reach, whatever the data (career site
/// and Fast Apply §5.7).
pub const UNCONFIRMED_PHONE_NOTICE: &str = "This request does not erase unconfirmed phone \
submissions. A phone submission that is not confirmed within 48 hours of its submission is \
deleted within 72 hours of its submission, and its file is queued for deletion.";

async fn note_phone_submissions(
    tx: &mut TenantTx,
    reference: &CandidateRef,
    request_id: Uuid,
) -> Result<(), DbError> {
    repo::privacy_requests::set_response(
        tx,
        reference.business_unit_id,
        request_id,
        UNCONFIRMED_PHONE_NOTICE,
    )
    .await
}

/// Writes a `withdrawn` row for every pair whose latest row is a grant that has not expired, with
/// the grant's notice and source (ADR 0004 §7 step 3), and returns those purposes. The evidence
/// is the requester's, but a `screening` row's is the ID of the message that made the choice, so
/// its withdrawal carries the grant's. The caller holds the candidate's row.
async fn withdraw_active_consents(
    tx: &mut TenantTx,
    reference: &CandidateRef,
    requester: &Requester,
    trace_id: Option<TraceId>,
) -> Result<Vec<Purpose>, DbError> {
    let unit = reference.business_unit_id;
    let candidate = reference.candidate_id;
    let now = reference.at;
    let mut withdrawn = Vec::new();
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
        let evidence_message_id = match latest.source {
            ConsentSource::Screening => latest.evidence_message_id.clone(),
            ConsentSource::Portal
            | ConsentSource::StaffRecorded
            | ConsentSource::ApplicationForm => evidence.clone(),
        };
        let record = ConsentRecord {
            id: ConsentId::new(),
            business_unit_id: unit,
            candidate_id: candidate,
            purpose,
            action: ConsentAction::Withdrawn,
            notice: latest.notice.clone(),
            source: latest.source,
            evidence_message_id,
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
        withdrawn.push(purpose);
    }
    Ok(withdrawn)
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

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn a_due_hold_can_only_move_forward(
            age_hours in 0i64..40_000,
            hold_days in 0u32..2000,
            overdue_hours in 0i64..40_000,
        ) {
            let now = Timestamp::UNIX_EPOCH;
            let activity = now - jiff::SignedDuration::from_hours(age_hours);
            let original = now - jiff::SignedDuration::from_hours(overdue_hours);
            let next = active_hold_end(activity, hold_days, now);
            prop_assert_eq!(next.is_some(), i64::from(hold_days)*24 > age_hours);
            if let Some(next) = next {
                prop_assert!(next > original);
                prop_assert_eq!(next.as_second() - activity.as_second(), i64::from(hold_days) * 86_400);
            }
        }
    }
}
