//! `portal_links` and `portal_sessions`, changed through a tenant transaction. Looking a link or
//! a session up by its token hash happens before the tenant is known, in the system-scope
//! functions of [`crate::portal`]. Only the SHA-256 of a token is stored.
//!
//! Every query filters on the transaction's organization, the candidate's business unit, and
//! the candidate (REL-01, ADR 0004 §6).

use jiff::Timestamp;

use crate::ai::Clock;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, PortalLinkId, PortalSessionId};
use crate::portal::{PortalAccess, PortalPrincipal};
use crate::repo::{micros, tenant_sql};
use crate::tenancy::TenantTx;

const INSERT_LINK: &str = "\
INSERT INTO portal_links (
    id, organization_id, business_unit_id, candidate_id, token_sha256, message_id, created_at,
    expires_at, email_sha256
)
SELECT $4, $1, $2, $3, $5, $6, to_timestamp($7::float8 / 1000000),
       to_timestamp($8::float8 / 1000000), sha256(convert_to(email, 'UTF8'))
FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
  AND anonymized_at IS NULL AND email IS NOT NULL AND ($9::text IS NULL OR email = $9)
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

/// Stores a magic link for one candidate of `unit` in the transaction's organization.
/// If an address was already selected for delivery, it must still match under the candidate
/// lock. Returns whether the link was stored.
pub async fn insert_link(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    link: &NewLink,
    recipient_email: Option<&str>,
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

const CURRENT_SESSION: &str = "\
SELECT EXISTS (
    SELECT 1 FROM portal_sessions s
    JOIN candidates c ON c.organization_id = s.organization_id
        AND c.business_unit_id = s.business_unit_id AND c.id = s.candidate_id
    WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2
      AND s.candidate_id = $3 AND s.id = $4
      AND s.email_sha256 = sha256(convert_to(c.email, 'UTF8'))
      AND s.idle_expires_at > to_timestamp($5::float8 / 1000000)
      AND s.absolute_expires_at > to_timestamp($5::float8 / 1000000)
)";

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
    Ok(sqlx::query_scalar(&tenant_sql(CURRENT_SESSION))
        .bind(organization)
        .bind(unit)
        .bind(candidate)
        .bind(principal.session_id.as_uuid())
        .bind(micros(clock.now()))
        .fetch_one(tx.conn())
        .await?)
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
