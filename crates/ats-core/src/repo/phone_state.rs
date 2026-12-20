//! What a change of a candidate's phone leaves behind (ADR 0010 sections 5 and 6): the number
//! marks, the end of a share, and the rows that tie the candidate to a proof of the old number.
//!
//! Every function runs in the transaction of the write that gained or lost the number, after the
//! candidate lock and under the exclusive number lock ([`super::number_locks`]), so the holder
//! count it reads is atomic with the change.

use jiff::Timestamp;

use crate::candidates::identity::Digest;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId};
use crate::repo::{micros, tenant_sql};
use crate::tenancy::TenantTx;

/// Records that some candidate of `unit` gained or lost the number `digest` now, with a fresh
/// draw of the order sequence.
pub(crate) async fn touch(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    digest: &Digest,
    now: Timestamp,
) -> Result<(), DbError> {
    const TOUCH: &str = "INSERT INTO identity_number_marks
    (organization_id, business_unit_id, phone_digest, touched_seq, touched_at)
SELECT $1, $2, $3, nextval('identity_order_seq'), to_timestamp($4::float8 / 1000000)
WHERE EXISTS (SELECT 1 FROM organizations WHERE /*tenant*/id = $1)
ON CONFLICT (organization_id, business_unit_id, phone_digest)
DO UPDATE SET touched_seq = EXCLUDED.touched_seq, touched_at = EXCLUDED.touched_at";
    sqlx::query(&tenant_sql(TOUCH))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(digest.as_bytes())
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// A candidate of `unit` now holds `digest` (a create, or a correction that set it).
pub(crate) async fn gained(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    digest: &Digest,
    now: Timestamp,
) -> Result<(), DbError> {
    touch(tx, unit, digest, now).await
}

/// A candidate of `unit` no longer holds `digest`, and the row already shows it. When two or more
/// records held the number, the share ends at this point; when none is left, the share row goes.
/// `candidate` is the record that lost it: its rows that tie it to a proof of the number go too
/// (holder rows, evidence links, selections), and its open recovery challenges end, because each
/// one named the number that it no longer holds.
pub(crate) async fn lost(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    digest: &Digest,
    now: Timestamp,
) -> Result<(), DbError> {
    const HOLDERS: &str = "SELECT count(*) FROM candidates
WHERE /*tenant*/organization_id = $1 AND phone_digest = $2 AND anonymized_at IS NULL";
    const SHARE: &str =
        "INSERT INTO identity_number_shares (organization_id, phone_digest, unshared_seq)
SELECT $1, $2, nextval('identity_order_seq')
WHERE EXISTS (SELECT 1 FROM organizations WHERE /*tenant*/id = $1)
ON CONFLICT (organization_id, phone_digest) DO UPDATE SET unshared_seq = EXCLUDED.unshared_seq";
    const UNSHARE: &str = "DELETE FROM identity_number_shares
WHERE /*tenant*/organization_id = $1 AND phone_digest = $2";
    let organization = tx.organization_id().as_uuid();
    // The row already shows the loss, so `left` is the number of holders after it.
    let left: i64 = sqlx::query_scalar(&tenant_sql(HOLDERS))
        .bind(organization)
        .bind(digest.as_bytes())
        .fetch_one(tx.conn())
        .await?;
    if left >= 1 {
        sqlx::query(&tenant_sql(SHARE))
            .bind(organization)
            .bind(digest.as_bytes())
            .execute(tx.conn())
            .await?;
    } else {
        sqlx::query(&tenant_sql(UNSHARE))
            .bind(organization)
            .bind(digest.as_bytes())
            .execute(tx.conn())
            .await?;
    }
    touch(tx, unit, digest, now).await?;
    crate::identity::notice::cancel_open(tx, unit, candidate).await?;
    forget_proofs(tx, unit, candidate, now).await
}

/// Deletes every phone notice row of `candidate` (an erasure).
pub(crate) async fn delete_notice_rows(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<(), DbError> {
    const DELETE: &str = "DELETE FROM privacy_notices
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3";
    sqlx::query(&tenant_sql(DELETE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Ends what ties `candidate` to a proof of its old number: holder rows, evidence links and
/// selections go, and its open recovery challenges are used up.
async fn forget_proofs(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    now: Timestamp,
) -> Result<(), DbError> {
    const DELETES: [&str; 3] = [
        "DELETE FROM identity_delivery_holders
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
        "DELETE FROM identity_evidence_links
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
        "DELETE FROM identity_selections
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
    ];
    const RECOVERY: &str =
        "UPDATE identity_challenges SET used_at = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
  AND purpose = 'recovery' AND used_at IS NULL";
    let organization = tx.organization_id().as_uuid();
    for query in DELETES {
        sqlx::query(&tenant_sql(query))
            .bind(organization)
            .bind(unit.as_uuid())
            .bind(candidate.as_uuid())
            .execute(tx.conn())
            .await?;
    }
    sqlx::query(&tenant_sql(RECOVERY))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// The open `portal_sign_in` challenges of `digest` go when no non-anonymized candidate of the
/// organization holds it any more (the last-holder check of an erasure, ADR 0010 section 5,
/// **Expiry and erasure**). It runs as a statement of its own, after the erasure took the
/// exclusive number lock, so it sees what an earlier holder of the lock committed.
pub(crate) async fn delete_sign_in_challenges_if_unheld(
    tx: &mut TenantTx,
    digest: &Digest,
) -> Result<(), DbError> {
    const DELETE: &str = "DELETE FROM identity_challenges
WHERE /*tenant*/organization_id = $1 AND phone_digest = $2 AND purpose = 'portal_sign_in'
  AND used_at IS NULL
  AND NOT EXISTS (SELECT 1 FROM candidates c
                  WHERE c.organization_id = $1 AND c.phone_digest = $2 AND c.anonymized_at IS NULL)";
    sqlx::query(&tenant_sql(DELETE))
        .bind(tx.organization_id().as_uuid())
        .bind(digest.as_bytes())
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Why the grant gate refused a grant whose proof is a phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantRefusal {
    /// The phone is not enrolled or has lapsed, the proof was requested before the enrollment, or
    /// the number stopped being shared after it (`consent.phone_not_enrolled`).
    NotEnrolled,
    /// More than one non-anonymized candidate of the organization holds the number
    /// (`consent.phone_shared_number`).
    SharedNumber,
}

/// What a phone session of a candidate may do, read at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Standing {
    /// The phone is enrolled and has not lapsed (the tier that reads the rest of the overview).
    pub enrolled: bool,
    /// `None` when a grant would be written.
    pub refusal: Option<GrantRefusal>,
}

/// The grant gate of ADR 0010 section 5 (**A phone session is limited, in three tiers**): whether
/// a grant on the proof of a phone may be written for `candidate`.
///
/// The caller holds the candidate row `FOR UPDATE`. The gate takes the number lock shared, as the
/// last lock of the transaction, so the holder count it reads is exact when the grant commits.
/// `proof_issue_seq` is the `issue_seq` of the challenge that produced the proof.
pub(crate) async fn grant_gate(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    proof_issue_seq: i64,
    now: Timestamp,
) -> Result<Result<(), GrantRefusal>, DbError> {
    let standing = standing(tx, unit, candidate, proof_issue_seq, now, true).await?;
    Ok(standing.refusal.map_or(Ok(()), Err))
}

/// Reads the same state as [`grant_gate`] without taking the number lock, for a read that only
/// says whether the portal should offer the grant (`can_grant_consent`). A write still goes
/// through [`grant_gate`].
pub(crate) async fn standing(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    proof_issue_seq: i64,
    now: Timestamp,
    lock: bool,
) -> Result<Standing, DbError> {
    use sqlx::Row;
    const READ: &str = "SELECT c.phone_digest, c.phone_enrollment_seq,
       COALESCE(c.phone_enrolled_at + interval '12 months' > to_timestamp($4::float8 / 1000000), false) AS current,
       COALESCE((SELECT s.unshared_seq FROM identity_number_shares s
                 WHERE s.organization_id = c.organization_id AND s.phone_digest = c.phone_digest), 0) AS unshared
FROM candidates c
WHERE /*tenant*/c.organization_id = $1 AND c.business_unit_id = $2 AND c.id = $3";
    const HOLDERS: &str = "SELECT count(*) FROM candidates
WHERE /*tenant*/organization_id = $1 AND phone_digest = $2 AND anonymized_at IS NULL";
    let refused = |enrolled| Standing {
        enrolled,
        refusal: Some(GrantRefusal::NotEnrolled),
    };
    let organization = tx.organization_id().as_uuid();
    // With the lock, the first read names the number to lock and the second runs after it (a
    // statement of `READ COMMITTED` sees what committed before the lock was granted), so the share
    // state and the holder count cannot be older than the last holder change.
    let mut row = None;
    for round in 0..if lock { 2 } else { 1 } {
        row = sqlx::query(&tenant_sql(READ))
            .bind(organization)
            .bind(unit.as_uuid())
            .bind(candidate.as_uuid())
            .bind(micros(now))
            .fetch_optional(tx.conn())
            .await?;
        let Some(digest) = row
            .as_ref()
            .and_then(|found| {
                found
                    .try_get::<Option<Vec<u8>>, _>("phone_digest")
                    .transpose()
            })
            .transpose()?
        else {
            return Ok(refused(false));
        };
        if lock && round == 0 {
            let mut first = [0u8; 8];
            first.copy_from_slice(&digest[..8]);
            sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
                .bind(i64::from_be_bytes(first))
                .execute(tx.conn())
                .await?;
        }
    }
    let Some(row) = row else {
        return Ok(refused(false));
    };
    let digest: Vec<u8> = row.try_get("phone_digest")?;
    let Some(enrollment_seq) = row.try_get::<Option<i64>, _>("phone_enrollment_seq")? else {
        return Ok(refused(false));
    };
    let current: bool = row.try_get("current")?;
    if !current {
        return Ok(refused(false));
    }
    let unshared: i64 = row.try_get("unshared")?;
    if proof_issue_seq <= enrollment_seq || enrollment_seq <= unshared {
        return Ok(refused(true));
    }
    let holders: i64 = sqlx::query_scalar(&tenant_sql(HOLDERS))
        .bind(organization)
        .bind(&digest)
        .fetch_one(tx.conn())
        .await?;
    Ok(Standing {
        enrolled: true,
        refusal: (holders > 1).then_some(GrantRefusal::SharedNumber),
    })
}
