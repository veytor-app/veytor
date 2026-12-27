//! Candidate data changes made by the privacy registry.

use jiff::Timestamp;
use uuid::Uuid;

use crate::candidates::identity::Digest;
use crate::country_packs::{NoticeLocale, stage_label};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId};
use crate::repo::{micros, phone_state, tenant_sql};
use crate::tenancy::TenantTx;

pub(crate) struct ApplicationHistoryRow {
    pub id: Uuid,
    pub job_title: String,
    pub from_stage: Option<String>,
    pub to_stage: Option<String>,
    pub moved_at_micros: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct StoredHistoryRow {
    id: Uuid,
    job_title: String,
    locale: String,
    from_name: Option<String>,
    from_key: Option<String>,
    to_name: Option<String>,
    to_key: Option<String>,
    moved_at_micros: Option<i64>,
}

/// Reads the candidate's applications with complete stage history, including archived stages.
/// A default stage is named in the candidate's stored locale, `en-US` when that is not one the
/// product is written in. The caller holds the candidate lock for the export transaction.
pub(crate) async fn application_history(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<Vec<ApplicationHistoryRow>, DbError> {
    const HISTORY: &str = "SELECT a.id, j.title AS job_title, c.locale,
    src.name AS from_name, src.default_key AS from_key,
    dst.name AS to_name, dst.default_key AS to_key,
    (EXTRACT(EPOCH FROM t.moved_at) * 1000000)::bigint AS moved_at_micros
FROM applications a
JOIN jobs j ON (j.organization_id, j.business_unit_id, j.id) =
    (a.organization_id, a.business_unit_id, a.job_id)
JOIN candidates c ON (c.organization_id, c.business_unit_id, c.id) =
    (a.organization_id, a.business_unit_id, a.candidate_id)
LEFT JOIN stage_transitions t ON (t.organization_id, t.business_unit_id, t.job_id, t.application_id) =
    (a.organization_id, a.business_unit_id, a.job_id, a.id)
LEFT JOIN pipeline_stages src ON (src.organization_id, src.business_unit_id, src.job_id, src.id) =
    (t.organization_id, t.business_unit_id, t.job_id, t.from_stage_id)
LEFT JOIN pipeline_stages dst ON (dst.organization_id, dst.business_unit_id, dst.job_id, dst.id) =
    (t.organization_id, t.business_unit_id, t.job_id, t.to_stage_id)
WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.candidate_id = $3
ORDER BY a.created_at, a.id, t.moved_at, t.id";
    let rows: Vec<StoredHistoryRow> = sqlx::query_as(&tenant_sql(HISTORY))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    Ok(rows.into_iter().map(named).collect())
}

fn named(row: StoredHistoryRow) -> ApplicationHistoryRow {
    let locale = NoticeLocale::parse(&row.locale).unwrap_or(NoticeLocale::EnUs);
    ApplicationHistoryRow {
        id: row.id,
        job_title: row.job_title,
        from_stage: stage_label(locale, row.from_name, row.from_key),
        to_stage: stage_label(locale, row.to_name, row.to_key),
        moved_at_micros: row.moved_at_micros,
    }
}

/// Clears the identifying fields, keeping the candidate for funnel counts. The caller holds the
/// candidate lock and has checked whether erasure already took place.
pub(crate) async fn anonymize(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    now: Timestamp,
) -> Result<(), DbError> {
    const ANONYMIZE: &str = "UPDATE candidates
SET full_name = NULL, email = NULL, phone = NULL, phone_digest = NULL,
    phone_revision = phone_revision + (phone IS NOT NULL)::int,
    phone_enrolled_at = NULL, phone_enrollment_seq = NULL, tax_id_kind = NULL, tax_id_digest = NULL,
    linkedin_url = NULL, postal_code = NULL, country_code = NULL, locale = DEFAULT,
    privacy_notice_status = NULL, privacy_notice_outcome = NULL, privacy_notice_due_at = NULL,
    privacy_notice_at = NULL, privacy_notice_address_kind = NULL,
    privacy_notice_address_digest = NULL, privacy_notice_reopened_at = NULL,
    privacy_notice_attempt_id = NULL, privacy_notice_attempt_digest = NULL,
    privacy_notice_attempt_origin = NULL, privacy_notice_legacy_redelivery = false,
    privacy_notice_claim_id = NULL, privacy_notice_claimed_at = NULL,
    privacy_notice_last_rejected_at_micros = NULL,
    desired_pay_min_cents = NULL, desired_pay_currency = NULL, desired_pay_period = NULL,
    desired_contract_types = '{}',
    anonymized_at = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 AND anonymized_at IS NULL";
    const DIGEST: &str = "SELECT phone_digest FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 AND anonymized_at IS NULL";
    let held: Option<Option<Vec<u8>>> = sqlx::query_scalar(&tenant_sql(DIGEST))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    sqlx::query(&tenant_sql(ANONYMIZE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    // The erasure deletes the candidate's phone notice rows (ADR 0010 section 7): a notice queued
    // for the number is never sent after it, and a late provider outcome finds no row.
    phone_state::delete_notice_rows(tx, unit, candidate).await?;
    if let Some(digest) = held.flatten().and_then(|bytes| Digest::from_bytes(&bytes)) {
        phone_state::lost(tx, unit, candidate, &digest, now).await?;
        phone_state::delete_sign_in_challenges_if_unheld(tx, &digest).await?;
    }
    Ok(())
}

/// The phone numbers the given candidates of the transaction's organization hold, for the number
/// locks of a batch. The caller holds the candidates' locks.
pub(crate) async fn phones(
    tx: &mut TenantTx,
    candidates: &[CandidateId],
) -> Result<Vec<String>, DbError> {
    const PHONES: &str = "SELECT phone FROM candidates
WHERE /*tenant*/organization_id = $1 AND id = ANY($2) AND phone IS NOT NULL";
    Ok(sqlx::query_scalar(&tenant_sql(PHONES))
        .bind(tx.organization_id().as_uuid())
        .bind(candidates.iter().map(|id| id.as_uuid()).collect::<Vec<_>>())
        .fetch_all(tx.conn())
        .await?)
}

/// Which candidates a sweeper step works on (consent and privacy spec §7.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SweepStep {
    /// A grant past its `expires_at` that is still the latest ledger row of its pair.
    ExpiredGrants,
    /// A scheduled erasure whose legal hold has ended.
    ScheduledErasures,
    /// A candidate past their retention date, not under a hold that is still running, and
    /// without a live `talent_pool` grant, which keeps the data until it expires (spec §6.4).
    RetentionEnded,
}

// Keep batch selection and the check under the candidate lock on the same criteria. A null
// `expires_at` is no expiry, so such a grant is live here as it is in Rust. Granted
// `talent_pool` rows always carry an expiry (the schema requires it), so for that purpose the
// null case does not occur.
macro_rules! retention_eligibility {
    () => {
        "
  AND c.anonymized_at IS NULL AND c.retention_until <= to_timestamp($2::float8 / 1000000)
  AND NOT EXISTS (
    SELECT 1 FROM privacy_requests r
    WHERE r.organization_id = c.organization_id AND r.candidate_id = c.id
      AND r.kind = 'erasure' AND r.status = 'scheduled'
      AND r.execute_after > to_timestamp($2::float8 / 1000000))
  AND NOT EXISTS (
    SELECT 1 FROM privacy_consents pool
    WHERE pool.organization_id = c.organization_id AND pool.candidate_id = c.id
      AND pool.purpose = 'talent_pool' AND pool.action = 'granted'
      AND (pool.expires_at IS NULL OR pool.expires_at > to_timestamp($2::float8 / 1000000))
      AND NOT EXISTS (
        SELECT 1 FROM privacy_consents later
        WHERE later.organization_id = pool.organization_id AND later.candidate_id = pool.candidate_id
          AND later.purpose = pool.purpose AND later.occurred_at > pool.occurred_at))"
    };
}

/// Locks up to `limit` candidates of the transaction's organization that `step` has work for at
/// `now`, in ID order, skipping rows another transaction holds (ADR 0004 §1, §7). Selected by
/// state, so a candidate whose work is done no longer matches. `after` is the last candidate of
/// the caller's previous selection, so finished ones are not read again; `None` starts from the
/// first. `excluded` lists candidates the caller skips for this run.
pub(crate) async fn lock_sweep_batch(
    tx: &mut TenantTx,
    step: SweepStep,
    now: Timestamp,
    limit: i64,
    after: Option<CandidateId>,
    excluded: &[CandidateId],
) -> Result<Vec<(BusinessUnitId, CandidateId)>, DbError> {
    const EXPIRED_GRANTS: &str = "SELECT c.business_unit_id, c.id FROM candidates c
WHERE /*tenant*/c.organization_id = $1 AND c.id > $5 AND c.id <> ALL($4)
  AND EXISTS (
    SELECT 1 FROM privacy_consents g
    WHERE g.organization_id = c.organization_id AND g.candidate_id = c.id
      AND g.action = 'granted' AND g.expires_at <= to_timestamp($2::float8 / 1000000)
      AND NOT EXISTS (
        SELECT 1 FROM privacy_consents later
        WHERE later.organization_id = g.organization_id AND later.candidate_id = g.candidate_id
          AND later.purpose = g.purpose AND later.occurred_at > g.occurred_at))
ORDER BY c.id
LIMIT $3
FOR UPDATE OF c SKIP LOCKED";
    const SCHEDULED_ERASURES: &str = "SELECT c.business_unit_id, c.id FROM candidates c
WHERE /*tenant*/c.organization_id = $1 AND c.id > $5 AND c.id <> ALL($4)
  AND EXISTS (
    SELECT 1 FROM privacy_requests r
    WHERE r.organization_id = c.organization_id AND r.candidate_id = c.id
      AND r.kind = 'erasure' AND r.status = 'scheduled'
      AND r.execute_after <= to_timestamp($2::float8 / 1000000))
ORDER BY c.id
LIMIT $3
FOR UPDATE OF c SKIP LOCKED";
    const RETENTION_ENDED: &str = concat!(
        "SELECT c.business_unit_id, c.id FROM candidates c
WHERE /*tenant*/c.organization_id = $1 AND c.id > $5 AND c.id <> ALL($4)",
        retention_eligibility!(),
        "
ORDER BY c.id
LIMIT $3
FOR UPDATE OF c SKIP LOCKED"
    );
    let query = match step {
        SweepStep::ExpiredGrants => EXPIRED_GRANTS,
        SweepStep::ScheduledErasures => SCHEDULED_ERASURES,
        SweepStep::RetentionEnded => RETENTION_ENDED,
    };
    let rows: Vec<(uuid::Uuid, uuid::Uuid)> = sqlx::query_as(&tenant_sql(query))
        .bind(tx.organization_id().as_uuid())
        .bind(micros(now))
        .bind(limit)
        .bind(excluded.iter().map(|id| id.as_uuid()).collect::<Vec<_>>())
        // No candidate has the nil ID, so it is before every one of them.
        .bind(after.map_or(uuid::Uuid::nil(), |id| id.as_uuid()))
        .fetch_all(tx.conn())
        .await?;
    Ok(rows
        .into_iter()
        .map(|(unit, id)| (BusinessUnitId::from_uuid(unit), CandidateId::from_uuid(id)))
        .collect())
}

/// Rechecks retention with a fresh statement snapshot after the caller locks the candidate.
pub(crate) async fn retention_ended(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    now: Timestamp,
) -> Result<bool, DbError> {
    const RETENTION_ENDED: &str = concat!(
        "SELECT EXISTS (
    SELECT 1 FROM candidates c
    WHERE /*tenant*/c.organization_id = $1 AND c.id = $3 AND c.business_unit_id = $4",
        retention_eligibility!(),
        ")"
    );
    let eligible = sqlx::query_scalar(&tenant_sql(RETENTION_ENDED))
        .bind(tx.organization_id().as_uuid())
        .bind(micros(now))
        .bind(candidate.as_uuid())
        .bind(unit.as_uuid())
        .fetch_one(tx.conn())
        .await?;
    Ok(eligible)
}
