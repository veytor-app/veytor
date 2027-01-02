//! `portal_links` and `portal_sessions`, changed through a tenant transaction. Looking a link or
//! a session up by its token hash happens before the tenant is known, in the system-scope
//! functions of [`crate::portal`]. Only the SHA-256 of a token is stored.
//!
//! Every query filters on the transaction's organization, the candidate's business unit, and
//! the candidate (REL-01, ADR 0004 §6).

use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;

use crate::ai::Clock;
use crate::candidates::identity::{Digest, DigestKeys, ProofKind};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, OrganizationId, PortalLinkId, PortalSessionId};
use crate::portal::{PortalAccess, PortalPrincipal};
use crate::repo::{micros, tenant_sql};
use crate::tenancy::TenantTx;

const INSERT_LINK: &str = "\
INSERT INTO portal_links (
    id, organization_id, business_unit_id, candidate_id, token_sha256, message_id, created_at,
    expires_at, proof_kind, proof_key_digest
)
SELECT $4, $1, $2, $3, $5, $6, to_timestamp($7::float8 / 1000000),
       to_timestamp($8::float8 / 1000000), 'email', $10
FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
  AND anonymized_at IS NULL AND email = $9
FOR SHARE";

const DELETE_SESSION: &str = "\
DELETE FROM portal_sessions
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3 AND id = $4";

/// The queries of this module, for the REL-01 test.
pub const UNIT_QUERIES: [&str; 2] = [INSERT_LINK, DELETE_SESSION];

/// A magic link to store: only the token's hash and the Message-ID of the email that carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewLink {
    pub id: PortalLinkId,
    pub token_sha256: [u8; 32],
    pub message_id: String,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
}

/// Stores a magic link for one candidate of `unit` in the transaction's organization, bound to
/// the email it is sent to (`proof_key_digest` is the keyed digest of `recipient_email`, ADR 0010
/// section 6). The candidate must still hold that email under the candidate lock. Returns whether
/// the link was stored.
pub async fn insert_link(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    link: &NewLink,
    recipient_email: &str,
    proof_key_digest: &Digest,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let inserted = sqlx::query(&tenant_sql(INSERT_LINK))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(link.id.as_uuid())
        .bind(&link.token_sha256[..])
        .bind(&link.message_id)
        .bind(micros(link.created_at))
        .bind(micros(link.expires_at))
        .bind(recipient_email)
        .bind(proof_key_digest.as_bytes())
        .execute(tx.conn())
        .await?
        .rows_affected();
    Ok(inserted == 1)
}

const LOCK_CANDIDATE: &str = "\
SELECT id FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
  AND anonymized_at IS NULL
FOR SHARE";

const LOCK_CANDIDATE_FOR_UPDATE: &str = "\
SELECT id FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
  AND anonymized_at IS NULL
FOR UPDATE";

/// The session's binding and the keys the candidate holds now. The comparison is made in Rust: the
/// binding is a keyed digest, which the database cannot compute.
const CURRENT_SESSION: &str = "\
SELECT s.proof_kind, s.proof_key_digest, c.email, c.phone
FROM portal_sessions s
JOIN candidates c ON c.organization_id = s.organization_id
    AND c.business_unit_id = s.business_unit_id AND c.id = s.candidate_id
WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2
  AND s.candidate_id = $3 AND s.id = $4
  AND c.anonymized_at IS NULL
  AND s.idle_expires_at > to_timestamp($5::float8 / 1000000)
  AND s.absolute_expires_at > to_timestamp($5::float8 / 1000000)";

const SESSION_EXPIRED: &str = "\
SELECT EXISTS (
    SELECT 1 FROM portal_sessions s
    WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2
      AND s.candidate_id = $3 AND s.id = $4
      AND (s.idle_expires_at <= to_timestamp($5::float8 / 1000000)
           OR s.absolute_expires_at <= to_timestamp($5::float8 / 1000000))
)";

/// Revalidates a session in the transaction that will serve the request. Read the session in a
/// fresh statement after locking the candidate, so a correction that committed while waiting
/// cannot leave a deleted session visible in the lock statement's snapshot. Sample the clock
/// after taking the lock so a session that expired while waiting is also refused. A session
/// that has already expired is refused before the lock is requested, with a plain read, so the
/// request never queues on the candidate while holding its pool connection.
pub(crate) async fn session_is_current(
    tx: &mut TenantTx,
    principal: &PortalPrincipal,
    access: PortalAccess,
    clock: &dyn Clock,
) -> Result<bool, DbError> {
    let organization = tx.organization_id().as_uuid();
    let unit = principal.business_unit_id.as_uuid();
    let candidate = principal.candidate_id.as_uuid();
    let expired: bool = sqlx::query_scalar(&tenant_sql(SESSION_EXPIRED))
        .bind(organization)
        .bind(unit)
        .bind(candidate)
        .bind(principal.session_id.as_uuid())
        .bind(micros(clock.now()))
        .fetch_one(tx.conn())
        .await?;
    if expired {
        return Ok(false);
    }
    let lock = match access {
        PortalAccess::Read => LOCK_CANDIDATE,
        PortalAccess::Write => LOCK_CANDIDATE_FOR_UPDATE,
    };
    let locked = sqlx::query(&tenant_sql(lock))
        .bind(organization)
        .bind(unit)
        .bind(candidate)
        .fetch_optional(tx.conn())
        .await?;
    if locked.is_none() {
        return Ok(false);
    }
    let Some(row) = sqlx::query(&tenant_sql(CURRENT_SESSION))
        .bind(organization)
        .bind(unit)
        .bind(candidate)
        .bind(principal.session_id.as_uuid())
        .bind(micros(clock.now()))
        .fetch_optional(tx.conn())
        .await?
    else {
        return Ok(false);
    };
    binding_holds(principal.keys(), tx.organization_id(), &row)
}

/// Whether the session row's `proof_kind` and `proof_key_digest` are those of the key the
/// candidate row holds now. `row` carries `proof_kind`, `proof_key_digest`, `email` and `phone`.
pub(crate) fn binding_holds(
    keys: &DigestKeys,
    organization: OrganizationId,
    row: &PgRow,
) -> Result<bool, DbError> {
    let kind: String = row.try_get("proof_kind")?;
    let stored: Vec<u8> = row.try_get("proof_key_digest")?;
    let Some(kind) = ProofKind::parse(&kind) else {
        return Ok(false);
    };
    let current: Option<String> = row.try_get(kind.as_str())?;
    Ok(keys.proves_current_key(organization, kind, current.as_deref(), &stored))
}

/// Deletes one session of one candidate of `unit`. Returns whether it existed.
pub async fn delete_session(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    session: PortalSessionId,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let deleted = sqlx::query(&tenant_sql(DELETE_SESSION))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(session.as_uuid())
        .execute(tx.conn())
        .await?
        .rows_affected();
    Ok(deleted == 1)
}

/// Revoke credentials for the changed key under the candidate lock (ADR 0010 section 6).
/// An export must stay revoked even if the old contact is restored. Review and dispute
/// requests retain their filing proof for the current-key check in resumes::privacy.
pub(crate) async fn revoke_proof(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    kind: ProofKind,
) -> Result<(), DbError> {
    const LINKS: &str = "DELETE FROM portal_links
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
          AND proof_kind = $4";
    const SESSIONS: &str = "DELETE FROM portal_sessions
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
          AND proof_kind = $4";
    const EXPORTS: &str = "UPDATE privacy_requests
        SET proof_kind = NULL, proof_key_digest = NULL, proof_phone_revision = NULL
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
          AND kind = 'export'
          AND (proof_kind = $4 OR ($4 = 'phone' AND proof_kind = 'identity_check'))";
    let organization = tx.organization_id().as_uuid();
    for query in [LINKS, SESSIONS, EXPORTS] {
        sqlx::query(&tenant_sql(query))
            .bind(organization)
            .bind(unit.as_uuid())
            .bind(candidate.as_uuid())
            .bind(kind.as_str())
            .execute(tx.conn())
            .await?;
    }
    Ok(())
}

/// Ends all portal sessions and removes sign-in links. The caller holds the candidate lock.
pub(crate) async fn revoke_sign_in(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<(), DbError> {
    const LINKS: &str = "DELETE FROM portal_links
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3";
    const SESSIONS: &str = "DELETE FROM portal_sessions
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3";
    let organization = tx.organization_id().as_uuid();
    for query in [LINKS, SESSIONS] {
        sqlx::query(&tenant_sql(query))
            .bind(organization)
            .bind(unit.as_uuid())
            .bind(candidate.as_uuid())
            .execute(tx.conn())
            .await?;
    }
    Ok(())
}

/// Deletes the identity proofs bound to one candidate: its selections, delivery holder rows,
/// evidence links, and recovery and offer proof challenges, by `candidate_id` only (ADR 0010 section 5, **Expiry
/// and erasure**). A digest match must never delete them, because another unit can hold the same
/// number. The caller holds the candidate lock.
pub(crate) async fn erase_identity_proofs(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<(), DbError> {
    const SELECTIONS: &str = "DELETE FROM identity_selections
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3";
    const HOLDERS: &str = "DELETE FROM identity_delivery_holders
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3";
    const EVIDENCE: &str = "DELETE FROM identity_evidence_links
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3";
    const RECOVERY: &str = "DELETE FROM identity_challenges
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
          AND purpose IN ('recovery', 'offer_proof')";
    const NOTICES: &str = "DELETE FROM privacy_notices
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3";
    let organization = tx.organization_id().as_uuid();
    for query in [SELECTIONS, HOLDERS, EVIDENCE, RECOVERY, NOTICES] {
        sqlx::query(&tenant_sql(query))
            .bind(organization)
            .bind(unit.as_uuid())
            .bind(candidate.as_uuid())
            .execute(tx.conn())
            .await?;
    }
    Ok(())
}

/// The key a live portal session of `candidate` proved, and its digest. `None` when the session
/// is gone or expired. Sample once after the caller locks the candidate and session.
pub(crate) async fn session_proof(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    session: PortalSessionId,
    override_time: Option<Timestamp>,
) -> Result<Option<(ProofKind, Vec<u8>)>, DbError> {
    const PROOF: &str = "WITH instant AS MATERIALIZED (
    SELECT coalesce(to_timestamp($5::float8 / 1000000), clock_timestamp()) AS at
)
SELECT proof_kind, proof_key_digest FROM portal_sessions CROSS JOIN instant
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3 AND id = $4
  AND idle_expires_at > instant.at AND absolute_expires_at > instant.at";
    let row = sqlx::query(&tenant_sql(PROOF))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(session.as_uuid())
        .bind(override_time.map(crate::repo::micros))
        .fetch_optional(tx.conn())
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let kind: String = row.try_get("proof_kind")?;
    let kind = [ProofKind::Email, ProofKind::Phone]
        .into_iter()
        .find(|known| known.as_str() == kind);
    Ok(kind.zip(row.try_get::<Option<Vec<u8>>, _>("proof_key_digest")?))
}
