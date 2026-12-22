//! The privacy notice columns of `candidates` (consent and privacy spec §5.1, §7.12).
//!
//! Every function takes the candidate's unit and filters on the organization and the unit
//! (REL-01). Each change is made by a caller that holds the candidate's row lock, so reading the
//! state, deciding, and writing it back is one step.

use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::candidates::identity::Digest;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId};
use crate::privacy::notice::{Attempt, Claim, NoticeOutcome, NoticeState, NoticeStatus};
use crate::repo::{from_micros, micros, record_query, tenant_sql};
use crate::tenancy::TenantTx;

macro_rules! columns {
    () => {
        "privacy_notice_status, privacy_notice_outcome,
       (extract(epoch FROM privacy_notice_due_at) * 1000000)::bigint AS privacy_notice_due_at,
       (extract(epoch FROM privacy_notice_at) * 1000000)::bigint AS privacy_notice_at,
       privacy_notice_address_kind, privacy_notice_address_digest,
       (extract(epoch FROM privacy_notice_reopened_at) * 1000000)::bigint AS privacy_notice_reopened_at,
       privacy_notice_attempt_id, privacy_notice_attempt_digest, privacy_notice_attempt_origin,
       privacy_notice_legacy_redelivery,
       privacy_notice_claim_id,
       (extract(epoch FROM privacy_notice_claimed_at) * 1000000)::bigint AS privacy_notice_claimed_at"
    };
}

const GET: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
  AND anonymized_at IS NULL"
);

const PUT: &str = "\
UPDATE candidates
SET privacy_notice_status = $4, privacy_notice_outcome = $5,
    privacy_notice_due_at = to_timestamp($6::float8 / 1000000),
    privacy_notice_at = to_timestamp($7::float8 / 1000000),
    privacy_notice_address_kind = $8, privacy_notice_address_digest = $9,
    privacy_notice_reopened_at = to_timestamp($10::float8 / 1000000),
    privacy_notice_attempt_id = $11, privacy_notice_attempt_digest = $12,
    privacy_notice_claim_id = $13,
    privacy_notice_claimed_at = to_timestamp($14::float8 / 1000000),
    privacy_notice_attempt_origin = $15, privacy_notice_legacy_redelivery = $16,
    privacy_notice_last_rejected_at_micros = CASE
        WHEN privacy_notice_attempt_id IS DISTINCT FROM $11 THEN NULL
        ELSE privacy_notice_last_rejected_at_micros
    END
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
  AND anonymized_at IS NULL";

/// Unclaimed pending attempts, with never-rejected notices first. The cutoff freezes
/// sweep eligibility against retries that finish during this run.
const PENDING: &str = "\
SELECT business_unit_id, id, privacy_notice_attempt_id,
       COALESCE(privacy_notice_last_rejected_at_micros, 0) AS last_rejection,
       (extract(epoch FROM privacy_notice_due_at) * 1000000)::bigint AS due_at_micros
FROM candidates
WHERE /*tenant*/organization_id = $1 AND anonymized_at IS NULL
  AND privacy_notice_status = 'pending' AND privacy_notice_claim_id IS NULL
  AND (privacy_notice_attempt_origin = ANY($3) OR ($4 AND privacy_notice_legacy_redelivery))
  AND COALESCE(privacy_notice_last_rejected_at_micros, 0) < $5
  AND ($8::uuid IS NULL
       OR (COALESCE(privacy_notice_last_rejected_at_micros, 0),
           COALESCE(privacy_notice_due_at, 'infinity'), id)
          > ($6, COALESCE(to_timestamp($7::float8 / 1000000), 'infinity'), $8))
ORDER BY COALESCE(privacy_notice_last_rejected_at_micros, 0),
         COALESCE(privacy_notice_due_at, 'infinity'), id
LIMIT $2";

const RELEASE_REJECTED: &str = "\
UPDATE candidates
SET privacy_notice_claim_id = NULL, privacy_notice_claimed_at = NULL,
    privacy_notice_last_rejected_at_micros = (extract(epoch FROM clock_timestamp()) * 1000000)::bigint
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

/// Whether the migration left a notice owed without a bound attempt.
const LEGACY_RECOVERY_NEEDED: &str = "\
SELECT EXISTS (
    SELECT 1 FROM candidates
    WHERE /*tenant*/organization_id = $1 AND anonymized_at IS NULL
      AND privacy_notice_status = 'pending' AND privacy_notice_legacy_redelivery
)";

/// Pending notices whose claim is older than `$2`: a dispatcher that died between its claim and
/// its outcome. Whether the provider was called is unknown.
const STALE_CLAIMS: &str = "\
SELECT business_unit_id, id
FROM candidates
WHERE /*tenant*/organization_id = $1 AND anonymized_at IS NULL
  AND privacy_notice_status = 'pending' AND privacy_notice_claim_id IS NOT NULL
  AND privacy_notice_claimed_at <= to_timestamp($2::float8 / 1000000)
ORDER BY id
LIMIT $3";

/// The queries of this module, for the REL-01 test.
pub const UNIT_QUERIES: [&str; 6] = [
    GET,
    PUT,
    PENDING,
    STALE_CLAIMS,
    LEGACY_RECOVERY_NEEDED,
    RELEASE_REJECTED,
];

fn read(row: &PgRow) -> Result<NoticeState, DbError> {
    let status: Option<String> = row.try_get("privacy_notice_status")?;
    let outcome: Option<String> = row.try_get("privacy_notice_outcome")?;
    let address_kind: Option<String> = row.try_get("privacy_notice_address_kind")?;
    let address_digest: Option<Vec<u8>> = row.try_get("privacy_notice_address_digest")?;
    let attempt_id: Option<Uuid> = row.try_get("privacy_notice_attempt_id")?;
    let attempt_digest: Option<Vec<u8>> = row.try_get("privacy_notice_attempt_digest")?;
    let claim_id: Option<Uuid> = row.try_get("privacy_notice_claim_id")?;
    let claimed_at: Option<i64> = row.try_get("privacy_notice_claimed_at")?;
    let timestamp = |name: &str| -> Result<Option<Timestamp>, DbError> {
        Ok(row.try_get::<Option<i64>, _>(name)?.map(from_micros))
    };
    let corrupt = |what: &'static str| DbError::Query(format!("privacy notice {what}").into());
    Ok(NoticeState {
        status: status
            .map(|status| NoticeStatus::parse(&status).ok_or_else(|| corrupt("status")))
            .transpose()?,
        outcome: outcome
            .map(|outcome| NoticeOutcome::parse(&outcome).ok_or_else(|| corrupt("outcome")))
            .transpose()?,
        due_at: timestamp("privacy_notice_due_at")?,
        at: timestamp("privacy_notice_at")?,
        address: match (address_kind, address_digest) {
            (Some(kind), Some(digest)) => Some((
                kind,
                Digest::from_bytes(&digest).ok_or_else(|| corrupt("address digest"))?,
            )),
            _ => None,
        },
        reopened_at: timestamp("privacy_notice_reopened_at")?,
        attempt: match (attempt_id, attempt_digest) {
            (Some(id), Some(digest)) => Some(Attempt {
                id,
                digest: Digest::from_bytes(&digest).ok_or_else(|| corrupt("attempt digest"))?,
                origin: row.try_get("privacy_notice_attempt_origin")?,
            }),
            _ => None,
        },
        legacy_redelivery: row.try_get("privacy_notice_legacy_redelivery")?,
        claim: match (claim_id, claimed_at) {
            (Some(id), Some(at)) => Some(Claim {
                id,
                at: from_micros(at),
            }),
            _ => None,
        },
    })
}

/// The notice state of a candidate of `unit` that is not anonymized, or `None`. The caller holds
/// the candidate's lock.
pub async fn get(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<Option<NoticeState>, DbError> {
    record_query(GET);
    let row = sqlx::query(&tenant_sql(GET))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.as_ref().map(read).transpose()
}

/// Writes `state` as the candidate's notice. The caller holds the candidate's lock. Returns
/// whether a candidate that is not anonymized was there.
pub async fn put(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    state: &NoticeState,
) -> Result<bool, DbError> {
    record_query(PUT);
    let done = sqlx::query(&tenant_sql(PUT))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(state.status.map(NoticeStatus::as_str))
        .bind(state.outcome.map(NoticeOutcome::as_str))
        .bind(state.due_at.map(micros))
        .bind(state.at.map(micros))
        .bind(state.address.as_ref().map(|(kind, _)| kind.as_str()))
        .bind(state.address.as_ref().map(|(_, digest)| digest.as_bytes()))
        .bind(state.reopened_at.map(micros))
        .bind(state.attempt.as_ref().map(|attempt| attempt.id))
        .bind(
            state
                .attempt
                .as_ref()
                .map(|attempt| attempt.digest.as_bytes()),
        )
        .bind(state.claim.as_ref().map(|claim| claim.id))
        .bind(state.claim.as_ref().map(|claim| micros(claim.at)))
        .bind(
            state
                .attempt
                .as_ref()
                .and_then(|attempt| attempt.origin.as_deref()),
        )
        .bind(state.legacy_redelivery)
        .execute(tx.conn())
        .await?
        .rows_affected();
    Ok(done == 1)
}

/// Moves a definitively rejected attempt behind untried notices and releases its claim.
pub(crate) async fn release_rejected(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<(), DbError> {
    record_query(RELEASE_REJECTED);
    sqlx::query(&tenant_sql(RELEASE_REJECTED))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Uses the same clock as rejection settlement, independent of the dispatcher's clock.
pub(crate) async fn sweep_cutoff(tx: &mut TenantTx) -> Result<i64, DbError> {
    Ok(
        sqlx::query_scalar("SELECT (extract(epoch FROM clock_timestamp()) * 1000000)::bigint")
            .fetch_one(tx.conn())
            .await?,
    )
}

/// A candidate the sweep looks at: its unit and ID, and the attempt it holds, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingNotice {
    pub unit: BusinessUnitId,
    pub candidate: CandidateId,
    pub attempt: Option<Uuid>,
    due_at_micros: Option<i64>,
    last_rejection: i64,
}

/// Up to `limit` pending, unclaimed notices of the transaction's organization whose origin
/// is in the deployment policy, including migration-only rows when recovery is configured.
/// The next page starts after the last notice from the preceding page.
pub async fn pending(
    tx: &mut TenantTx,
    limit: i64,
    origins: &[&str],
    recover_legacy: bool,
    cutoff: i64,
    after: Option<PendingNotice>,
) -> Result<Vec<PendingNotice>, DbError> {
    record_query(PENDING);
    let rows = sqlx::query(&tenant_sql(PENDING))
        .bind(tx.organization_id().as_uuid())
        .bind(limit)
        .bind(origins)
        .bind(recover_legacy)
        .bind(cutoff)
        .bind(after.map(|row| row.last_rejection))
        .bind(after.and_then(|row| row.due_at_micros))
        .bind(after.map(|row| row.candidate.as_uuid()))
        .fetch_all(tx.conn())
        .await?;
    rows.iter()
        .map(|row| {
            Ok(PendingNotice {
                unit: BusinessUnitId::from_uuid(row.try_get("business_unit_id")?),
                candidate: CandidateId::from_uuid(row.try_get("id")?),
                attempt: row.try_get("privacy_notice_attempt_id")?,
                due_at_micros: row.try_get("due_at_micros")?,
                last_rejection: row.try_get("last_rejection")?,
            })
        })
        .collect()
}

/// Whether any pending notice requires an origin for its first recovery attempt.
pub async fn legacy_recovery_needed(tx: &mut TenantTx) -> Result<bool, DbError> {
    record_query(LEGACY_RECOVERY_NEEDED);
    Ok(sqlx::query_scalar(&tenant_sql(LEGACY_RECOVERY_NEEDED))
        .bind(tx.organization_id().as_uuid())
        .fetch_one(tx.conn())
        .await?)
}

/// Up to `limit` pending notices whose claim began at or before `before`.
pub async fn stale_claims(
    tx: &mut TenantTx,
    before: Timestamp,
    limit: i64,
) -> Result<Vec<(BusinessUnitId, CandidateId)>, DbError> {
    record_query(STALE_CLAIMS);
    let rows = sqlx::query(&tenant_sql(STALE_CLAIMS))
        .bind(tx.organization_id().as_uuid())
        .bind(micros(before))
        .bind(limit)
        .fetch_all(tx.conn())
        .await?;
    rows.iter()
        .map(|row| {
            Ok((
                BusinessUnitId::from_uuid(row.try_get("business_unit_id")?),
                CandidateId::from_uuid(row.try_get("id")?),
            ))
        })
        .collect()
}
