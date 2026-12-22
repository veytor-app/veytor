//! The retention sweeper (consent and privacy spec §7.8; ADR 0004 §7).
//!
//! [`organizations_due`] and [`organizations_with_due_deletions`] are the system-scope reads: they
//! list the organizations with due work. They span every organization by design (ADR 0004 §7;
//! offers and onboarding spec §7.17), so they live here, outside `repo/` and its tenant-scoped
//! query tests, and return organization IDs only. [`sweep_organization`] then works inside one organization, under row-level security, in four
//! steps. Each step locks at most [`BATCH_SIZE`] candidates per transaction, selected by state
//! with `FOR UPDATE SKIP LOCKED`, and repeats until a batch comes back empty. Finished work no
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
use crate::privacy::registry::{CandidateRef, PrivacyError};
use crate::repo;
use crate::repo::candidate_data::SweepStep;
use crate::repo::object_deletions::DueClock;
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// The most candidates one sweeper transaction locks.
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

/// System scope: the organizations that have due work at `now`, in ID order. A grant past its
/// expiry that is still its pair's latest row, a scheduled erasure past its hold, a candidate past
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
    let scope = TenantScope::new(organization);
    let mut report = SweepReport {
        expired_grants: expire_grants(erasure.pool(), &scope, now).await?,
        ..SweepReport::default()
    };
    let scheduled =
        erase_batches(erasure, &scope, SweepStep::ScheduledErasures, cutoff, now).await?;
    report.skipped_candidates = scheduled.skipped;
    report.scheduled_erasures = scheduled.erased;
    let retention = erase_batches(erasure, &scope, SweepStep::RetentionEnded, cutoff, now).await?;
    report.retention_anonymized = retention.erased;
    report.skipped_candidates += retention.skipped;
    report.deletions_enqueued = reenqueue_stale_deletions(erasure, &scope, now).await?;
    Ok(report)
}

/// Step 1: an `expired` row for every grant past its expiry that is still the latest row of its
/// pair, after locking the candidate's row (ADR 0004 §1). A grant already followed by any row is
/// left alone.
async fn expire_grants(
    pool: &PgPool,
    scope: &TenantScope,
    now: Timestamp,
) -> Result<u64, PrivacyError> {
    let mut written = 0;
    loop {
        let mut tx = TenantTx::begin(pool, scope).await?;
        let batch = repo::candidate_data::lock_sweep_batch(
            &mut tx,
            SweepStep::ExpiredGrants,
            now,
            BATCH_SIZE,
            &[],
        )
        .await?;
        if batch.is_empty() {
            return Ok(written);
        }
        for (unit, candidate) in batch {
            written += expire_candidate_grants(&mut tx, unit, candidate, now).await?;
        }
        tx.commit().await?;
    }
}

async fn expire_candidate_grants(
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
        written += 1;
    }
    Ok(written)
}

/// Steps 2 and 3: the erasure function for every candidate `step` selects, a batch per
/// transaction.
async fn erase_batches(
    erasure: &Erasure,
    scope: &TenantScope,
    step: SweepStep,
    cutoff: Timestamp,
    now: Timestamp,
) -> Result<BatchOutcome, PrivacyError> {
    let mut outcome = BatchOutcome::default();
    let mut skipped: Vec<CandidateId> = Vec::new();
    loop {
        let mut tx = TenantTx::begin_read_committed(erasure.pool(), scope).await?;
        let batch =
            repo::candidate_data::lock_sweep_batch(&mut tx, step, cutoff, BATCH_SIZE, &skipped)
                .await?;
        if batch.is_empty() {
            return Ok(outcome);
        }
        // The candidate locks are held; now the number locks of every phone in the batch, in
        // ascending key order (ADR 0010 section 9). Two batches that share numbers across units
        // then queue on the same lock first and cannot each hold one and wait for the other.
        let candidates: Vec<CandidateId> = batch.iter().map(|(_, id)| *id).collect();
        let phones = repo::candidate_data::phones(&mut tx, &candidates).await?;
        repo::number_locks::lock(&mut tx, erasure.keys(), phones.iter().map(String::as_str))
            .await?;
        let mut erased = 0;
        let mut failed = None;
        for (business_unit_id, candidate_id) in batch {
            // A grant can commit between batch selection's snapshot and the candidate lock.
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
                Ok(receipt) => erased += u64::from(receipt.status == ErasureStatus::Completed),
                Err(error) => {
                    failed = Some((candidate_id, error));
                    break;
                }
            }
        }
        if let Some((candidate_id, error)) = failed {
            // The failed statement poisons the transaction: roll the whole batch back, leave the
            // candidate due, and run the batch again without it. The rollback is awaited, so the
            // batch's row locks are released before the retry's `SKIP LOCKED` selection runs.
            // Only the error class and IDs are logged; the error text can carry personal data.
            tx.rollback().await?;
            tracing::warn!(
                organization_id = %scope.organization_id().as_uuid(),
                candidate_id = %candidate_id.as_uuid(),
                error_class = error_class(&error),
                "retention sweep skipped a candidate whose erasure failed"
            );
            skipped.push(candidate_id);
            outcome.skipped += 1;
            continue;
        }
        tx.commit().await?;
        outcome.erased += erased;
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

/// Step 4: enqueues the deletion job again for every erasure whose outbox rows were written and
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
