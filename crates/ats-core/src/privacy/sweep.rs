//! The retention sweeper (consent and privacy spec §7.8; ADR 0004 §7).
//!
//! [`organizations_due`] and [`organizations_with_due_deletions`] are the system-scope reads: they
//! list the organizations with due work. They span every organization by design (ADR 0004 §7;
//! offers and onboarding spec §7.17), so they live here, outside `repo/` and its tenant-scoped
//! query tests, and return organization IDs only. [`sweep_organization`] then works inside one organization, under row-level security, in five
//! steps. The steps that work on candidates select them by state with `FOR UPDATE SKIP LOCKED`,
//! each selection after the last candidate of the one before, and start again from the first
//! candidate until a pass from there finds nothing. A transaction holds at most [`BATCH_SIZE`] candidates to
//! expire their grants, and exactly one to erase it (ADR 0014 A11). Finished work no
//! longer matches, so a second run changes nothing, two runs split the work, and a run that
//! stopped halfway leaves exactly the remaining work for the next.

use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;

use crate::country_packs::Purpose;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, ConsentId, OrganizationId};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::privacy::consents::{ConsentAction, ConsentRecord, next_occurred_at};
use crate::privacy::erasure::{Erasure, ErasureStatus, Requester};
use crate::privacy::export::handover_cutoff;
use crate::privacy::registry::{CandidateRef, PrivacyError};
use crate::repo;
use crate::repo::candidate_data::SweepStep;
use crate::repo::object_deletions::DueClock;
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// The most candidates or export proofs one sweeper transaction processes.
pub const BATCH_SIZE: i64 = 100;

/// How long an erasure's outbox row has been written and due before the sweeper enqueues its
/// deletion job again.
pub const STALE_DELETION_AGE: SignedDuration = SignedDuration::from_hours(24);

/// What one organization sweep did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SweepReport {
    /// `expired` rows written.
    pub expired_grants: u64,
    /// Candidates whose scheduled erasure ran.
    pub scheduled_erasures: u64,
    /// Candidates anonymized because their retention ended.
    pub retention_anonymized: u64,
    /// Deletion jobs enqueued again for erasure outbox rows written and due more than a day ago.
    pub deletions_enqueued: u64,
    /// Erasure skips: failures that this run left due for the next one (a candidate failing in both
    /// the scheduled and the retention step counts twice).
    pub skipped_candidates: u64,
}

/// System scope: the organizations that have due work at `now`, in ID order. An expired export
/// proof, an expired grant still the latest row of its pair, a scheduled erasure past its hold, a candidate past
/// their retention date without a live `talent_pool` grant, or an erasure's outbox row written
/// and due more than a day ago. A grant with a null `expires_at` has no expiry and is live, as
/// in Rust (`ConsentState::of`); granted `talent_pool` rows cannot have one (their expiry is
/// required by the schema), so there the null case does not occur.
pub async fn organizations_due(
    pool: &PgPool,
    now: Timestamp,
) -> Result<Vec<OrganizationId>, DbError> {
    const DUE: &str = "SELECT o.id FROM organizations o
WHERE EXISTS (
    SELECT 1 FROM candidates c
    WHERE c.organization_id = o.id AND c.anonymized_at IS NULL
      AND c.retention_until <= to_timestamp($1::float8 / 1000000)
      AND NOT EXISTS (
        SELECT 1 FROM privacy_consents pool
        WHERE pool.organization_id = c.organization_id AND pool.candidate_id = c.id
          AND pool.purpose = 'talent_pool' AND pool.action = 'granted'
          AND (pool.expires_at IS NULL OR pool.expires_at > to_timestamp($1::float8 / 1000000))
          AND NOT EXISTS (
            SELECT 1 FROM privacy_consents later
            WHERE later.organization_id = pool.organization_id
              AND later.candidate_id = pool.candidate_id
              AND later.purpose = pool.purpose AND later.occurred_at > pool.occurred_at)))
  OR EXISTS (
    SELECT 1 FROM privacy_requests r
    WHERE r.organization_id = o.id AND r.status = 'scheduled'
      AND r.execute_after <= to_timestamp($1::float8 / 1000000))
  OR EXISTS (
    SELECT 1 FROM privacy_requests r
    WHERE r.organization_id = o.id AND r.kind = 'export' AND r.status = 'completed'
      AND ((r.proof_kind IN ('email', 'phone') AND r.completed_at <= to_timestamp($3::float8 / 1000000))
        OR (r.proof_kind = 'identity_check' AND r.completed_at <= to_timestamp($4::float8 / 1000000))))
  OR EXISTS (
    SELECT 1 FROM privacy_consents g
    WHERE g.organization_id = o.id AND g.action = 'granted'
      AND g.expires_at <= to_timestamp($1::float8 / 1000000)
      AND NOT EXISTS (
        SELECT 1 FROM privacy_consents later
        WHERE later.organization_id = g.organization_id AND later.candidate_id = g.candidate_id
          AND later.purpose = g.purpose AND later.occurred_at > g.occurred_at))
  OR EXISTS (
    SELECT 1 FROM candidates c
    WHERE c.organization_id = o.id AND c.anonymized_at IS NULL
      AND c.privacy_notice_status = 'pending')
  OR EXISTS (
    SELECT 1 FROM object_deletions d
    WHERE d.organization_id = o.id AND d.erasure_request_id IS NOT NULL
      AND GREATEST(d.created_at, d.due_at) <= to_timestamp($2::float8 / 1000000))
ORDER BY o.id";
    let stale = now
        .checked_sub(STALE_DELETION_AGE)
        .unwrap_or(Timestamp::MIN);
    let mut tx = SystemTx::begin(pool).await?;
    let ids: Vec<uuid::Uuid> = sqlx::query_scalar(DUE)
        .bind(repo::micros(now))
        .bind(repo::micros(stale))
        .bind(repo::micros(export_proof_cutoff(now)))
        .bind(repo::micros(handover_cutoff(now)))
        .fetch_all(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(ids.into_iter().map(OrganizationId::from_uuid).collect())
}

/// System scope: the organizations with an `object_deletions` row due on `clock` and not waiting
/// for its next attempt after a failed one, in ID order (offers and onboarding spec §7.17).
pub async fn organizations_with_due_deletions(
    pool: &PgPool,
    clock: &DueClock,
) -> Result<Vec<OrganizationId>, DbError> {
    const DUE: &str = "SELECT o.id FROM organizations o
WHERE EXISTS (
    SELECT 1 FROM object_deletions d
    WHERE d.organization_id = o.id
      AND d.due_at <= COALESCE(to_timestamp($1::float8 / 1000000), now())
      AND (d.next_attempt_at IS NULL
           OR d.next_attempt_at <= COALESCE(to_timestamp($1::float8 / 1000000), now())))
ORDER BY o.id";
    let mut tx = SystemTx::begin(pool).await?;
    let ids: Vec<uuid::Uuid> = sqlx::query_scalar(DUE)
        .bind(clock.bind())
        .fetch_all(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(ids.into_iter().map(OrganizationId::from_uuid).collect())
}

/// Sweeps one organization at `now` (spec §7.8), in its own tenant scope.
pub async fn sweep_organization(
    erasure: &Erasure,
    organization: OrganizationId,
    now: Timestamp,
) -> Result<SweepReport, PrivacyError> {
    sweep_dispatched(erasure, organization, now, now).await
}

/// Select erasures at dispatch, but check live holds and record completion at execution.
pub(super) async fn sweep_dispatched(
    erasure: &Erasure,
    organization: OrganizationId,
    cutoff: Timestamp,
    now: Timestamp,
) -> Result<SweepReport, PrivacyError> {
    erasure.prepare().await?;
    let scope = TenantScope::new(organization);
    purge_expired_export_proofs(erasure, &scope, now).await?;
    let mut report = SweepReport {
        expired_grants: expire_grants(erasure, &scope, now).await?,
        ..SweepReport::default()
    };
    let scheduled = erase_each(erasure, &scope, SweepStep::ScheduledErasures, cutoff, now).await?;
    report.skipped_candidates = scheduled.skipped;
    report.scheduled_erasures = scheduled.erased;
    let retention = erase_each(erasure, &scope, SweepStep::RetentionEnded, cutoff, now).await?;
    report.retention_anonymized = retention.erased;
    report.skipped_candidates += retention.skipped;
    report.deletions_enqueued = reenqueue_stale_deletions(erasure, &scope, now).await?;
    Ok(report)
}

/// The audio link expires one hour after completion (§7.14). Redelivery does not extend it.
fn export_proof_cutoff(now: Timestamp) -> Timestamp {
    now.checked_sub(SignedDuration::from_hours(1))
        .unwrap_or(Timestamp::MIN)
}

/// Only request rows are touched. Skip locked rows so a concurrent correction or erasure
/// can finish, and leave any still due for the next sweep.
async fn purge_expired_export_proofs(
    erasure: &Erasure,
    scope: &TenantScope,
    now: Timestamp,
) -> Result<(), PrivacyError> {
    let portal = export_proof_cutoff(now);
    let handover = handover_cutoff(now);
    loop {
        let mut tx = TenantTx::begin(erasure.pool(), scope).await?;
        let cleared = repo::privacy_requests::clear_expired_export_proofs(
            &mut tx, portal, handover, BATCH_SIZE,
        )
        .await?;
        tx.commit().await?;
        if cleared < BATCH_SIZE as u64 {
            return Ok(());
        }
    }
}

/// An `expired` row for every grant past its expiry that is still the latest row of its
/// pair, after locking the candidate's row (ADR 0004 §1). A grant already followed by any row is
/// left alone.
async fn expire_grants(
    erasure: &Erasure,
    scope: &TenantScope,
    now: Timestamp,
) -> Result<u64, PrivacyError> {
    let mut written = 0;
    let mut after = None;
    loop {
        let mut tx = TenantTx::begin(erasure.pool(), scope).await?;
        let batch = repo::candidate_data::lock_sweep_batch(
            &mut tx,
            SweepStep::ExpiredGrants,
            now,
            BATCH_SIZE,
            after,
            &[],
        )
        .await?;
        let last = batch.last().map(|&(_, candidate)| candidate);
        if last.is_none() && after.is_none() {
            return Ok(written);
        }
        // An empty selection ends a pass; the next one starts from the first candidate.
        after = last;
        for (unit, candidate) in batch {
            written += expire_candidate_grants(erasure, &mut tx, unit, candidate, now).await?;
        }
        tx.commit().await?;
    }
}

async fn expire_candidate_grants(
    erasure: &Erasure,
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    now: Timestamp,
) -> Result<u64, DbError> {
    let mut written = 0;
    for purpose in Purpose::ALL {
        let Some(grant) = repo::privacy_consents::latest(tx, unit, candidate, purpose).await?
        else {
            continue;
        };
        let Some(expiry) = grant.expires_at.filter(|expiry| *expiry <= now) else {
            continue;
        };
        if grant.action != ConsentAction::Granted {
            continue;
        }
        // The row records when the grant ended, kept after the grant itself.
        let record = ConsentRecord {
            id: ConsentId::new(),
            business_unit_id: unit,
            candidate_id: candidate,
            purpose,
            action: ConsentAction::Expired,
            notice: grant.notice.clone(),
            source: grant.source,
            evidence_message_id: None,
            expires_at: None,
            occurred_at: next_occurred_at(Some(grant.occurred_at), expiry),
        };
        repo::privacy_consents::append(tx, &record).await?;
        repo::audit_logs::append(
            tx,
            &NewAuditEntry {
                business_unit_id: Some(unit),
                actor: Actor::System,
                subject: Subject::Candidate(candidate),
                event: AuditEvent::ConsentExpired {
                    purpose,
                    consent_id: record.id,
                    grant_id: grant.id,
                    notice_version: record.notice.version,
                },
                trace_id: None,
                occurred_at: now,
            },
        )
        .await?;
        // Expiry purges like a withdrawal (resume matching spec §7.11).
        if purpose == Purpose::AiScoring {
            erasure.enqueue_purge(tx, unit, candidate).await?;
            crate::pipeline::events::record_candidates_changed(tx, unit, candidate).await?;
        }
        written += 1;
    }
    Ok(written)
}

/// Steps 2 and 3: the erasure function for every candidate `step` selects, one candidate per
/// transaction, committed before the next is selected (ADR 0014 A11). An erasure holds the intake
/// cutoff of the candidate's email and its submission locks, so none is held for another
/// candidate's work.
async fn erase_each(
    erasure: &Erasure,
    scope: &TenantScope,
    step: SweepStep,
    cutoff: Timestamp,
    now: Timestamp,
) -> Result<BatchOutcome, PrivacyError> {
    let mut outcome = BatchOutcome::default();
    let mut skipped: Vec<CandidateId> = Vec::new();
    let mut after = None;
    loop {
        let mut tx = TenantTx::begin_read_committed(erasure.pool(), scope).await?;
        let claimed =
            repo::candidate_data::lock_sweep_batch(&mut tx, step, cutoff, 1, after, &skipped)
                .await?;
        let Some(&(business_unit_id, candidate_id)) = claimed.first() else {
            // The pass is over. Only a pass from the first candidate proves nothing is left.
            if after.take().is_none() {
                return Ok(outcome);
            }
            continue;
        };
        after = Some(candidate_id);
        // The candidate lock is held; now the number lock of its phone (ADR 0010 section 9).
        let phones = repo::candidate_data::phones(&mut tx, &[candidate_id]).await?;
        repo::number_locks::lock(&mut tx, erasure.keys(), phones.iter().map(String::as_str))
            .await?;
        // A grant can commit between the selection's snapshot and the candidate lock.
        // Scheduled erasures already withdraw consent and refuse new grants.
        if step == SweepStep::RetentionEnded
            && !repo::candidate_data::retention_ended(
                &mut tx,
                business_unit_id,
                candidate_id,
                cutoff,
            )
            .await?
        {
            continue;
        }
        let reference = CandidateRef {
            business_unit_id,
            candidate_id,
            at: now,
        };
        match erasure
            .erase_due(&mut tx, &reference, Requester::Retention, None, cutoff)
            .await
        {
            Ok(receipt) => {
                tx.commit().await?;
                outcome.erased += u64::from(receipt.status == ErasureStatus::Completed);
            }
            Err(error) => {
                // The failed statement poisons the transaction: roll it back and leave the
                // candidate due. The rollback is awaited, so its locks are released before the
                // next `SKIP LOCKED` selection. Only the error class and IDs are logged; the
                // error text can carry personal data.
                tx.rollback().await?;
                tracing::warn!(
                    organization_id = %scope.organization_id().as_uuid(),
                    candidate_id = %candidate_id.as_uuid(),
                    error_class = error_class(&error),
                    "retention sweep skipped a candidate whose erasure failed"
                );
                skipped.push(candidate_id);
                outcome.skipped += 1;
            }
        }
    }
}

/// What one erasure step did.
#[derive(Default)]
struct BatchOutcome {
    erased: u64,
    skipped: u64,
}

/// The error's variant, never its text.
fn error_class(error: &PrivacyError) -> &'static str {
    match error {
        PrivacyError::NotFound => "not_found",
        PrivacyError::Anonymized => "anonymized",
        PrivacyError::IdentityCheckPending => "identity_check_pending",
        PrivacyError::Database(_) => "database",
    }
}

/// Enqueues the deletion job again for every erasure whose outbox rows were written and
/// due more than a day ago, so a lost job never leaves an object behind.
async fn reenqueue_stale_deletions(
    erasure: &Erasure,
    scope: &TenantScope,
    now: Timestamp,
) -> Result<u64, PrivacyError> {
    let before = now
        .checked_sub(STALE_DELETION_AGE)
        .unwrap_or(Timestamp::MIN);
    let mut tx = TenantTx::begin(erasure.pool(), scope).await?;
    let requests = repo::object_deletions::stale_requests(&mut tx, before).await?;
    for request in &requests {
        erasure.enqueue_deletion(&mut tx, *request).await?;
    }
    tx.commit().await?;
    Ok(requests.len() as u64)
}
