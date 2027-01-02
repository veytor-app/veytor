//! The phone privacy notice (ADR 0010 section 7): the `privacy_notices` rows and the lane that
//! sends them.
//!
//! A row is created in the transaction that creates the candidate or changes its phone, under the
//! candidate's lock ([`ensure_row`]), and ends in the transaction that changes the phone again
//! ([`cancel_open`]). The sweep never holds a notice row while it waits for a candidate: it lists
//! the candidates that have an open `pending` row with no lock, locks each candidate
//! `FOR UPDATE SKIP LOCKED` first, and only then reads the row and claims it with a conditional
//! `UPDATE … WHERE delivery = 'pending'`, so two overlapping sweeps make one provider call.
//!
//! A deferral is the durable state: when the `notice` allowance or the number's `notice` cap is
//! full the claim rolls back, the row stays `pending`, and a later day sends it, inside its claim
//! limit (`due_at`). The claim limit is not the legal deadline, which is only
//! `candidates.privacy_notice_due_at`.

use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use sqlx::Row as _;
use uuid::Uuid;

use crate::ai::Clock;
use crate::candidates::identity::Digest;
use crate::country_packs::NoticeLocale;
use crate::db::DbError;
use crate::identity::channel::{CodeChannel, CodeMessage, CodeSendError};
use crate::identity::delivery::{MAX_ATTEMPTS, QuotaLane, STALE_CLAIM, day_of, take_quota};
use crate::ids::{BusinessUnitId, CandidateId, OrganizationId};
use crate::pipeline::automations::StageEntryDispatch;
use crate::portal::portal_path;
use crate::privacy::audit::{Actor, AuditEvent, Undelivered};
use crate::privacy::notice::{AuditContext, NoticeOutcome, NoticeStatus, audit as write_audit};
use crate::repo::{self, micros, tenant_sql};
use crate::tenancy::{TenantScope, TenantTx};

/// The claim limit of a row: 30 days after its creation.
pub const CLAIM_WINDOW: SignedDuration = SignedDuration::from_hours(30 * 24);

/// How many rows one sweep of one organization works on.
const SWEEP_BATCH: i64 = 100;

/// A closed row stays this long, then the purge deletes it.
pub const RETAIN_CLOSED: SignedDuration = SignedDuration::from_hours(90 * 24);

/// Notices still awaiting delivery across all units, regardless of the day or quota lane usage.
pub async fn deferred_count(tx: &mut TenantTx, now: Timestamp) -> Result<i64, DbError> {
    const COUNT: &str = "SELECT count(*) FROM privacy_notices
WHERE /*tenant*/organization_id = $1 AND outcome = 'pending' AND delivery = 'pending'
  AND due_at > to_timestamp($2::float8 / 1000000)";
    Ok(sqlx::query_scalar(&tenant_sql(COUNT))
        .bind(tx.organization_id().as_uuid())
        .bind(micros(now))
        .fetch_one(tx.conn())
        .await?)
}

/// Opens the notice row of the candidate's current phone, and ends any open row of another
/// number. Idempotent: the row of the current number is kept. The caller holds the candidate's
/// lock.
pub async fn ensure_row(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    now: Timestamp,
) -> Result<(), DbError> {
    const CLOSE_OTHER: &str = "UPDATE privacy_notices p
SET outcome = 'cancelled', closed_at = to_timestamp($4::float8 / 1000000)
FROM candidates c
WHERE /*tenant*/p.organization_id = $1 AND p.business_unit_id = $2 AND p.candidate_id = $3
  AND p.outcome = 'pending' AND c.organization_id = p.organization_id AND c.id = p.candidate_id
  AND c.phone_digest IS DISTINCT FROM p.phone_digest";
    const INSERT: &str = "INSERT INTO privacy_notices
    (id, organization_id, business_unit_id, candidate_id, phone_digest, created_at, due_at,
     outcome, delivery)
SELECT $4, c.organization_id, c.business_unit_id, c.id, c.phone_digest,
       to_timestamp($5::float8 / 1000000), to_timestamp($6::float8 / 1000000), 'pending', 'pending'
FROM candidates c
WHERE /*tenant*/c.organization_id = $1 AND c.business_unit_id = $2 AND c.id = $3
  AND c.phone_digest IS NOT NULL AND c.anonymized_at IS NULL
ON CONFLICT (organization_id, candidate_id) WHERE outcome = 'pending' DO NOTHING";
    let organization = tx.organization_id().as_uuid();
    sqlx::query(&tenant_sql(CLOSE_OTHER))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    let mut due = now.checked_add(CLAIM_WINDOW).unwrap_or(Timestamp::MAX);
    if let Some(deadline) = repo::outreach::profile(tx, unit, candidate)
        .await?
        .and_then(|p| p.due_at.filter(|deadline| *deadline > now))
    {
        due = deadline;
    }
    sqlx::query(&tenant_sql(INSERT))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(Uuid::new_v4())
        .bind(micros(now))
        .bind(micros(due))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Ends the candidate's open row (`cancelled`): the phone it was for changed or was removed, or
/// the notice no longer goes by phone. A late provider outcome writes `WHERE delivery =
/// 'claimed' AND outcome = 'pending'` and so changes nothing on it. The caller holds the
/// candidate's lock.
pub async fn cancel_open(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<(), DbError> {
    const CANCEL: &str = "UPDATE privacy_notices
SET outcome = 'cancelled', closed_at = clock_timestamp()
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
  AND outcome = 'pending'";
    sqlx::query(&tenant_sql(CANCEL))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// What the lane needs to send: the channel, the clock and the public origin of the link.
#[derive(Clone)]
pub struct NoticeLane {
    pub outreach_hash: Option<crate::messaging::hash_key::HashKey>,
    pub channel: Arc<dyn CodeChannel>,
    pub clock: Arc<dyn Clock>,
    /// The deployment's public origin; the message carries the unit's public privacy page.
    pub origin: String,
    /// Wakes the stage emails that wait for the notice.
    pub stages: Arc<dyn StageEntryDispatch>,
}

impl std::fmt::Debug for NoticeLane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NoticeLane").finish_non_exhaustive()
    }
}

/// What one sweep did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SweepReport {
    pub sent: u64,
    pub ambiguous: u64,
    /// Refused by the allowance or the number's cap, or not sent by the provider: still `pending`.
    pub deferred: u64,
    /// The claim limit passed unsent: `channel_unavailable`.
    pub expired: u64,
    /// A candidate that a correction, an erasure or another sweep held: found again next wake.
    pub skipped: u64,
}

fn system_context() -> AuditContext {
    AuditContext {
        actor: Actor::System,
        trace_id: None,
    }
}

/// The open row of a candidate read under its lock.
struct NoticeRow {
    id: Uuid,
    unit: BusinessUnitId,
    digest: Vec<u8>,
    delivery: String,
    claimed_at: Option<i64>,
}

/// The candidate's facts the lane needs, read under its lock.
struct Holder {
    unit: BusinessUnitId,
    phone: Option<String>,
    digest: Option<Vec<u8>>,
    locale: String,
    has_email: bool,
}

/// Locks the candidate `FOR UPDATE`, skipping it when `skip` and another transaction holds it.
/// `None` when it is not there, anonymized, or skipped.
async fn lock_candidate(
    tx: &mut TenantTx,
    candidate: CandidateId,
    skip: bool,
) -> Result<Option<Holder>, DbError> {
    const WAIT: &str =
        "SELECT business_unit_id, phone, phone_digest, locale, email IS NOT NULL AND NOT (
    privacy_notice_outcome IS NOT DISTINCT FROM 'phone' AND EXISTS (
      SELECT 1 FROM candidate_sourcing_profiles p WHERE p.organization_id=candidates.organization_id
      AND p.candidate_id=candidates.id AND p.privacy_notice_due_at IS NOT NULL
      AND p.privacy_notice_given_at IS NULL)) AS has_email
FROM candidates WHERE /*tenant*/organization_id = $1 AND id = $2 AND anonymized_at IS NULL
FOR UPDATE";
    const SKIP: &str =
        "SELECT business_unit_id, phone, phone_digest, locale, email IS NOT NULL AND NOT (
    privacy_notice_outcome IS NOT DISTINCT FROM 'phone' AND EXISTS (
      SELECT 1 FROM candidate_sourcing_profiles p WHERE p.organization_id=candidates.organization_id
      AND p.candidate_id=candidates.id AND p.privacy_notice_due_at IS NOT NULL
      AND p.privacy_notice_given_at IS NULL)) AS has_email
FROM candidates WHERE /*tenant*/organization_id = $1 AND id = $2 AND anonymized_at IS NULL
FOR UPDATE SKIP LOCKED";
    let query = if skip { SKIP } else { WAIT };
    let row = sqlx::query(&tenant_sql(query))
        .bind(tx.organization_id().as_uuid())
        .bind(candidate.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.map(|row| {
        Ok(Holder {
            unit: BusinessUnitId::from_uuid(row.try_get("business_unit_id")?),
            phone: row.try_get("phone")?,
            digest: row.try_get("phone_digest")?,
            locale: row.try_get("locale")?,
            has_email: row.try_get("has_email")?,
        })
    })
    .transpose()
}

async fn open_row(tx: &mut TenantTx, candidate: CandidateId) -> Result<Option<NoticeRow>, DbError> {
    const OPEN: &str = "SELECT id, business_unit_id, phone_digest, delivery, send_attempts,
       reserved_day::text AS reserved_day,
       (extract(epoch FROM claimed_at) * 1000000)::bigint AS claimed_at
FROM privacy_notices
WHERE /*tenant*/organization_id = $1 AND candidate_id = $2 AND outcome = 'pending'
FOR UPDATE";
    let row = sqlx::query(&tenant_sql(OPEN))
        .bind(tx.organization_id().as_uuid())
        .bind(candidate.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.map(|row| {
        Ok(NoticeRow {
            id: row.try_get("id")?,
            unit: BusinessUnitId::from_uuid(row.try_get("business_unit_id")?),
            digest: row.try_get("phone_digest")?,
            delivery: row.try_get("delivery")?,
            claimed_at: row.try_get("claimed_at")?,
        })
    })
    .transpose()
}

/// Whether the candidate still holds the number the row was created for and the notice is owed
/// by that phone alone.
fn holds(holder: &Holder, row: &NoticeRow) -> bool {
    !holder.has_email && holder.phone.is_some() && holder.digest.as_deref() == Some(&row.digest[..])
}

/// Sweeps one organization: ends the stale claims, expires the rows whose claim limit passed,
/// and sends the pending ones.
pub async fn sweep_organization(
    pool: &sqlx::PgPool,
    lane: &NoticeLane,
    organization: OrganizationId,
) -> Result<SweepReport, DbError> {
    const CANDIDATES: &str = "SELECT candidate_id FROM privacy_notices
WHERE /*tenant*/organization_id = $1 AND outcome = 'pending'
  AND ((delivery IN ('pending', 'claimed')) OR due_at <= to_timestamp($2::float8 / 1000000))
ORDER BY created_at, id LIMIT $3";
    let scope = TenantScope::new(organization);
    let now = lane.clock.now();
    let mut tx = TenantTx::begin_read_committed(pool, &scope).await?;
    let candidates: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(CANDIDATES))
        .bind(organization.as_uuid())
        .bind(micros(now))
        .bind(SWEEP_BATCH)
        .fetch_all(tx.conn())
        .await?;
    tx.commit().await?;
    let mut report = SweepReport::default();
    for id in candidates {
        let step = process_candidate(pool, lane, organization, CandidateId::from_uuid(id)).await?;
        report.sent += u64::from(step == Step::Sent);
        report.ambiguous += u64::from(step == Step::Ambiguous);
        report.deferred += u64::from(step == Step::Deferred);
        report.expired += u64::from(step == Step::Expired);
        report.skipped += u64::from(step == Step::Skipped);
    }
    Ok(report)
}

/// What one candidate's turn did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Sent,
    Ambiguous,
    Deferred,
    Expired,
    Skipped,
    /// Nothing to do: no open row, or a row that is not owed any more.
    Idle,
}

/// Works on the open row of one candidate: the stale claim, the expiry, or one claim, check and
/// call. Safe to run twice and to run concurrently.
pub async fn process_candidate(
    pool: &sqlx::PgPool,
    lane: &NoticeLane,
    organization: OrganizationId,
    candidate: CandidateId,
) -> Result<Step, DbError> {
    // One more pass than the attempts: a pass that finds a new UTC day claims again.
    for _ in 0..=MAX_ATTEMPTS {
        let claimed = match claim(pool, lane, organization, candidate).await? {
            Claim::Step(step) => return Ok(step),
            Claim::Won(claimed) => claimed,
        };
        match authorize(pool, lane, organization, candidate, &claimed).await? {
            Authorized::Go => {}
            Authorized::NewDay => continue,
            Authorized::No => return Ok(Step::Idle),
        }
        let locale = NoticeLocale::parse(&claimed.locale).unwrap_or(NoticeLocale::EnUs);
        let answer = lane
            .channel
            .send_code(
                organization,
                &claimed.destination,
                locale,
                &CodeMessage::Notice {
                    link: claimed.link.clone(),
                },
                claimed.row,
            )
            .await;
        let outcome = match answer {
            Ok(_) => Sent::Yes,
            Err(CodeSendError::Unavailable | CodeSendError::NotSent) => Sent::No,
            Err(CodeSendError::Ambiguous) => Sent::Maybe,
        };
        // A definitive non-acceptance leaves the row `pending`: the next attempt is the next
        // sweep's, up to the attempts the row allows.
        return settle(pool, lane, organization, candidate, &claimed, outcome).await;
    }
    Ok(Step::Deferred)
}

#[derive(Debug)]
struct Claimed {
    row: Uuid,
    destination: String,
    locale: String,
    link: String,
    digest: Vec<u8>,
}

enum Claim {
    Won(Claimed),
    Step(Step),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sent {
    Yes,
    No,
    Maybe,
}

/// The claim: under the candidate's lock, resolves a stale claim, expires a row whose limit
/// passed, or claims the row exclusively and reserves one send of `today` in the `notice` lane,
/// all committed before the provider is called.
async fn claim(
    pool: &sqlx::PgPool,
    lane: &NoticeLane,
    organization: OrganizationId,
    candidate: CandidateId,
) -> Result<Claim, DbError> {
    const CLAIM: &str = "UPDATE privacy_notices
SET delivery = 'claimed', claimed_at = to_timestamp($3::float8 / 1000000),
    send_attempts = send_attempts + 1
WHERE /*tenant*/organization_id = $1 AND id = $2 AND outcome = 'pending'
  AND delivery = 'pending' AND send_attempts < $4
  AND due_at > to_timestamp($3::float8 / 1000000)
RETURNING send_attempts, reserved_day::text AS reserved_day";
    const RESERVED: &str =
        "UPDATE privacy_notices SET reserved_lane = 'notice', reserved_day = $3::date
WHERE /*tenant*/organization_id = $1 AND id = $2";
    let scope = TenantScope::new(organization);
    let now = lane.clock.now();
    let mut tx = TenantTx::begin_read_committed(pool, &scope).await?;
    let Some(holder) = lock_candidate(&mut tx, candidate, true).await? else {
        tx.rollback().await?;
        return Ok(Claim::Step(Step::Skipped));
    };
    let Some(row) = open_row(&mut tx, candidate).await? else {
        tx.rollback().await?;
        return Ok(Claim::Step(Step::Idle));
    };
    let due_passed: bool = sqlx::query_scalar(&tenant_sql(
        "SELECT due_at <= to_timestamp($3::float8 / 1000000) FROM privacy_notices
WHERE /*tenant*/organization_id = $1 AND id = $2",
    ))
    .bind(organization.as_uuid())
    .bind(row.id)
    .bind(micros(now))
    .fetch_one(tx.conn())
    .await?;
    // A claim nobody resolved is billed and never retried.
    let stale = row.delivery == "claimed"
        && row.claimed_at.is_some_and(|at| {
            at < micros(
                now.checked_sub(STALE_CLAIM)
                    .unwrap_or(Timestamp::UNIX_EPOCH),
            )
        });
    if stale {
        close(&mut tx, &row, "ambiguous", "ambiguous", now).await?;
        let state_changed =
            ambiguous_state(&mut tx, &holder, &row, now, lane.stages.as_ref()).await?;
        tx.commit().await?;
        return Ok(Claim::Step(if state_changed {
            Step::Ambiguous
        } else {
            Step::Idle
        }));
    }
    if row.delivery == "claimed" {
        tx.rollback().await?;
        return Ok(Claim::Step(Step::Skipped));
    }
    if !holds(&holder, &row) {
        // The row belongs to a number the candidate no longer holds, or to a candidate that now
        // has an email: it is not owed. The write that changed it ends the row; this is the belt.
        sqlx::query(&tenant_sql(
            "UPDATE privacy_notices SET outcome = 'cancelled', closed_at = to_timestamp($3::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2 AND outcome = 'pending'",
        ))
        .bind(organization.as_uuid())
        .bind(row.id)
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        return Ok(Claim::Step(Step::Idle));
    }
    if due_passed {
        close(&mut tx, &row, "channel_unavailable", "failed", now).await?;
        expire_state(&mut tx, &row, now, lane.stages.as_ref()).await?;
        tx.commit().await?;
        return Ok(Claim::Step(Step::Expired));
    }
    let organization_row = repo::organizations::current(&mut tx)
        .await?
        .ok_or_else(|| DbError::Query("the organization is gone".into()))?;
    let link = format!(
        "{}{}",
        lane.origin.trim_end_matches('/'),
        portal_path(&organization_row.slug)
    );
    sqlx::query("SAVEPOINT claim").execute(tx.conn()).await?;
    let claimed = sqlx::query(&tenant_sql(CLAIM))
        .bind(organization.as_uuid())
        .bind(row.id)
        .bind(micros(now))
        .bind(MAX_ATTEMPTS)
        .fetch_optional(tx.conn())
        .await?;
    let Some(claimed) = claimed else {
        tx.rollback().await?;
        return Ok(Claim::Step(Step::Idle));
    };
    let reserved_day: Option<String> = claimed.try_get("reserved_day")?;
    let today = day_of(now);
    if reserved_day.as_deref() != Some(&today) {
        let taken = take_quota(
            tx.conn(),
            organization.as_uuid(),
            &row.digest,
            QuotaLane::Notice,
            &today,
        )
        .await?;
        if !taken {
            // A deferral is the durable state: the row stays pending and a later day sends it.
            sqlx::query("ROLLBACK TO SAVEPOINT claim")
                .execute(tx.conn())
                .await?;
            sqlx::query("RELEASE SAVEPOINT claim")
                .execute(tx.conn())
                .await?;
            tx.commit().await?;
            return Ok(Claim::Step(Step::Deferred));
        }
        sqlx::query(&tenant_sql(RESERVED))
            .bind(organization.as_uuid())
            .bind(row.id)
            .bind(&today)
            .execute(tx.conn())
            .await?;
    }
    sqlx::query("RELEASE SAVEPOINT claim")
        .execute(tx.conn())
        .await?;
    let destination = holder.phone.clone().unwrap_or_default();
    let claimed = Claimed {
        row: row.id,
        destination,
        locale: holder.locale.clone(),
        link,
        digest: row.digest.clone(),
    };
    tx.commit().await?;
    Ok(Claim::Won(claimed))
}

enum Authorized {
    Go,
    NewDay,
    No,
}

/// The last check before the provider call: re-reads the candidate under its lock and the clock
/// after it. Only then the attempt is authorized. A correction or an erasure that commits before
/// this lock is granted ends the row, so nothing is called; one that commits after it cannot
/// recall the call (the residual ADR 0010 section 7 states).
async fn authorize(
    pool: &sqlx::PgPool,
    lane: &NoticeLane,
    organization: OrganizationId,
    candidate: CandidateId,
    claimed: &Claimed,
) -> Result<Authorized, DbError> {
    let scope = TenantScope::new(organization);
    let mut tx = TenantTx::begin_read_committed(pool, &scope).await?;
    let holder = lock_candidate(&mut tx, candidate, false).await?;
    // The clock is read after the lock is granted.
    let now = lane.clock.now();
    let row = sqlx::query(&tenant_sql(
        "SELECT outcome, delivery, reserved_day::text AS reserved_day,
       due_at > to_timestamp($3::float8 / 1000000) AS open
FROM privacy_notices WHERE /*tenant*/organization_id = $1 AND id = $2 FOR UPDATE",
    ))
    .bind(organization.as_uuid())
    .bind(claimed.row)
    .bind(micros(now))
    .fetch_optional(tx.conn())
    .await?;
    let Some(row) = row else {
        tx.rollback().await?;
        return Ok(Authorized::No);
    };
    let outcome: String = row.try_get("outcome")?;
    let delivery: String = row.try_get("delivery")?;
    let reserved_day: Option<String> = row.try_get("reserved_day")?;
    let open: bool = row.try_get("open")?;
    let holds_still = holder.as_ref().is_some_and(|holder| {
        !holder.has_email
            && holder.phone.is_some()
            && holder.digest.as_deref() == Some(&claimed.digest[..])
    });
    let result = if outcome != "pending" || delivery != "claimed" {
        Authorized::No
    } else if !holds_still || !open {
        // Nothing is called: the claim is over.
        sqlx::query(&tenant_sql(
            "UPDATE privacy_notices SET delivery = 'failed'
WHERE /*tenant*/organization_id = $1 AND id = $2 AND delivery = 'claimed'",
        ))
        .bind(organization.as_uuid())
        .bind(claimed.row)
        .execute(tx.conn())
        .await?;
        Authorized::No
    } else if reserved_day.as_deref() != Some(&day_of(now)) {
        sqlx::query(&tenant_sql(
            "UPDATE privacy_notices SET delivery = 'pending'
WHERE /*tenant*/organization_id = $1 AND id = $2 AND delivery = 'claimed'",
        ))
        .bind(organization.as_uuid())
        .bind(claimed.row)
        .execute(tx.conn())
        .await?;
        Authorized::NewDay
    } else {
        sqlx::query(&tenant_sql(
            "UPDATE privacy_notices SET dispatched_attempt = send_attempts
WHERE /*tenant*/organization_id = $1 AND id = $2 AND delivery = 'claimed'",
        ))
        .bind(organization.as_uuid())
        .bind(claimed.row)
        .execute(tx.conn())
        .await?;
        Authorized::Go
    };
    tx.commit().await?;
    Ok(result)
}

/// Writes the outcome of the one call, `WHERE delivery = 'claimed' AND outcome = 'pending'`: a
/// late outcome changes nothing on a cancelled or deleted row, and the candidate's notice moves
/// only while the row is still the one that was claimed.
async fn settle(
    pool: &sqlx::PgPool,
    lane: &NoticeLane,
    organization: OrganizationId,
    candidate: CandidateId,
    claimed: &Claimed,
    sent: Sent,
) -> Result<Step, DbError> {
    let scope = TenantScope::new(organization);
    let mut tx = TenantTx::begin_read_committed(pool, &scope).await?;
    let holder = lock_candidate(&mut tx, candidate, false).await?;
    let now = lane.clock.now();
    let (delivery, outcome) = match sent {
        Sent::Yes => ("sent", "sent"),
        Sent::Maybe => ("ambiguous", "ambiguous"),
        Sent::No => ("pending", "pending"),
    };
    let written = sqlx::query(&tenant_sql(
        "UPDATE privacy_notices
SET delivery = CASE WHEN $3 = 'pending' AND send_attempts >= $6 THEN 'failed' ELSE $3 END,
    outcome = $4,
    closed_at = CASE WHEN $4 = 'pending' THEN NULL ELSE to_timestamp($5::float8 / 1000000) END
WHERE /*tenant*/organization_id = $1 AND id = $2 AND delivery = 'claimed' AND outcome = 'pending'",
    ))
    .bind(organization.as_uuid())
    .bind(claimed.row)
    .bind(delivery)
    .bind(outcome)
    .bind(micros(now))
    .bind(MAX_ATTEMPTS)
    .execute(tx.conn())
    .await?
    .rows_affected()
        == 1;
    let step = if !written {
        Step::Idle
    } else {
        match (sent, holder) {
            (Sent::Yes, Some(holder)) => {
                let digest = Digest::from_bytes(&claimed.digest);
                if holder.digest.as_deref() == Some(&claimed.digest[..])
                    && let Some(digest) = digest
                {
                    sent_state(&mut tx, &holder, candidate, digest, now).await?;
                    if let Some(hash) = &lane.outreach_hash {
                        repo::outreach::notice::record_other(
                            &mut tx,
                            holder.unit,
                            candidate,
                            now,
                            Some(hash),
                            lane.stages.as_ref(),
                        )
                        .await?;
                    }
                }
                Step::Sent
            }
            (Sent::Maybe, Some(holder)) => {
                let row = NoticeRow {
                    id: claimed.row,
                    unit: holder.unit,
                    digest: claimed.digest.clone(),
                    delivery: "ambiguous".to_owned(),
                    claimed_at: None,
                };
                ambiguous_state(&mut tx, &holder, &row, now, lane.stages.as_ref()).await?;
                Step::Ambiguous
            }
            (Sent::No, _) => Step::Deferred,
            (_, None) => Step::Idle,
        }
    };
    tx.commit().await?;
    Ok(step)
}

/// Sets a row closed with its outcome and delivery.
async fn close(
    tx: &mut TenantTx,
    row: &NoticeRow,
    outcome: &str,
    delivery: &str,
    now: Timestamp,
) -> Result<(), DbError> {
    sqlx::query(&tenant_sql(
        "UPDATE privacy_notices SET outcome = $3, delivery = $4,
    closed_at = to_timestamp($5::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2 AND outcome = 'pending'",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(row.id)
    .bind(outcome)
    .bind(delivery)
    .bind(micros(now))
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// The candidate's notice after the provider accepted the message: `sent` by phone, bound to the
/// digest of the number, only while it still reads `pending` by phone.
async fn sent_state(
    tx: &mut TenantTx,
    holder: &Holder,
    candidate: CandidateId,
    digest: Digest,
    now: Timestamp,
) -> Result<(), DbError> {
    let Some(mut state) = repo::privacy_notice::get(tx, holder.unit, candidate).await? else {
        return Ok(());
    };
    if !(state.status == Some(NoticeStatus::Pending) && state.outcome == Some(NoticeOutcome::Phone))
    {
        return Ok(());
    }
    state.status = Some(NoticeStatus::Sent);
    state.outcome = Some(NoticeOutcome::Phone);
    state.at = Some(now);
    state.address = Some(("phone".to_owned(), digest));
    state.reopened_at = None;
    repo::privacy_notice::put(tx, holder.unit, candidate, &state).await?;
    write_audit(
        tx,
        holder.unit,
        candidate,
        &system_context(),
        AuditEvent::PrivacyNoticeSent { channel: "phone" },
        now,
    )
    .await
}

/// The candidate's notice after an unresolved call: `ambiguous`, never retried, staff give it
/// another way. Returns whether the notice moved.
async fn ambiguous_state(
    tx: &mut TenantTx,
    holder: &Holder,
    row: &NoticeRow,
    now: Timestamp,
    stages: &dyn StageEntryDispatch,
) -> Result<bool, DbError> {
    let candidate = candidate_of(tx, row).await?;
    let Some(mut state) = repo::privacy_notice::get(tx, holder.unit, candidate).await? else {
        return Ok(false);
    };
    if !(state.status == Some(NoticeStatus::Pending) && state.outcome == Some(NoticeOutcome::Phone))
    {
        return Ok(false);
    }
    state.status = Some(NoticeStatus::Ambiguous);
    repo::outreach::notice::wake_stage(tx, candidate, stages).await?;
    state.outcome = Some(NoticeOutcome::Phone);
    repo::privacy_notice::put(tx, holder.unit, candidate, &state).await?;
    write_audit(
        tx,
        holder.unit,
        candidate,
        &system_context(),
        AuditEvent::PrivacyNoticeAmbiguous { channel: "phone" },
        now,
    )
    .await?;
    Ok(true)
}

/// The candidate's notice when the row's claim limit passed unsent: `channel_unavailable`.
async fn expire_state(
    tx: &mut TenantTx,
    row: &NoticeRow,
    now: Timestamp,
    stages: &dyn StageEntryDispatch,
) -> Result<(), DbError> {
    let candidate = candidate_of(tx, row).await?;
    let Some(mut state) = repo::privacy_notice::get(tx, row.unit, candidate).await? else {
        return Ok(());
    };
    if !(state.status == Some(NoticeStatus::Pending) && state.outcome == Some(NoticeOutcome::Phone))
    {
        return Ok(());
    }
    state.status = Some(NoticeStatus::Undelivered);
    state.outcome = Some(NoticeOutcome::ChannelUnavailable);
    state.at = None;
    repo::privacy_notice::put(tx, row.unit, candidate, &state).await?;
    repo::outreach::notice::wake_stage(tx, candidate, stages).await?;
    write_audit(
        tx,
        row.unit,
        candidate,
        &system_context(),
        AuditEvent::PrivacyNoticeUndelivered {
            outcome: Undelivered::ChannelUnavailable,
        },
        now,
    )
    .await
}

async fn candidate_of(tx: &mut TenantTx, row: &NoticeRow) -> Result<CandidateId, DbError> {
    let id: Uuid = sqlx::query_scalar(&tenant_sql(
        "SELECT candidate_id FROM privacy_notices WHERE /*tenant*/organization_id = $1 AND id = $2",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(row.id)
    .fetch_one(tx.conn())
    .await?;
    Ok(CandidateId::from_uuid(id))
}
