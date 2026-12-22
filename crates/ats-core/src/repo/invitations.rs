//! `invitations` and `invitation_memberships`, read and changed through the caller's own tenant
//! transaction. Looking an invitation up by its token happens before the tenant is known, in
//! system scope ([`crate::auth::invitations`]).
//!
//! An invitation is *pending* while it is neither accepted nor revoked; an expired pending
//! invitation can still be resent. Only the SHA-256 of its token is stored.

use std::collections::BTreeMap;

use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::auth::OrgRole;
use crate::auth::permissions::BusinessUnitRole;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, InvitationId, UserId};
use crate::repo::{from_micros, micros, tenant_sql};
use crate::tenancy::TenantTx;

/// An invitation of the caller's organization. `Debug` never shows the email.
#[derive(Clone, PartialEq, Eq)]
pub struct Invitation {
    pub id: InvitationId,
    /// Trimmed and lowercased. Personal data: never log it.
    pub email: String,
    pub org_role: OrgRole,
    /// The memberships the invited person gets on acceptance (`member` invitations only).
    pub memberships: BTreeMap<BusinessUnitId, BusinessUnitRole>,
    pub invited_by: UserId,
    /// The SHA-256 of the current link's token: the invitation's version (ADR 0007 §2). Never
    /// shown by `Debug`.
    pub token_hash: [u8; 32],
    pub created_at: Timestamp,
    pub sent_at: Timestamp,
    pub expires_at: Timestamp,
    pub accepted_at: Option<Timestamp>,
    pub revoked_at: Option<Timestamp>,
}

impl Invitation {
    /// Neither accepted nor revoked (it may have expired).
    pub fn is_pending(&self) -> bool {
        self.accepted_at.is_none() && self.revoked_at.is_none()
    }
}

impl std::fmt::Debug for Invitation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Invitation")
            .field("id", &self.id)
            .field("email", &"[REDACTED]")
            .field("org_role", &self.org_role)
            .field("memberships", &self.memberships)
            .field("invited_by", &self.invited_by)
            .field("created_at", &self.created_at)
            .field("sent_at", &self.sent_at)
            .field("expires_at", &self.expires_at)
            .field("accepted_at", &self.accepted_at)
            .field("revoked_at", &self.revoked_at)
            .finish()
    }
}

/// An invitation to store. `email` is already normalized; the units of `memberships` are already
/// known to belong to the transaction's organization.
pub struct NewInvitation<'a> {
    pub id: InvitationId,
    pub email: &'a str,
    pub org_role: OrgRole,
    pub memberships: &'a BTreeMap<BusinessUnitId, BusinessUnitRole>,
    pub invited_by: UserId,
    pub token_hash: [u8; 32],
    pub now: Timestamp,
    pub expires_at: Timestamp,
}

macro_rules! columns {
    () => {
        "id, email, org_role, invited_by, token_hash,
       (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
       (extract(epoch FROM sent_at) * 1000000)::bigint AS sent_at,
       (extract(epoch FROM expires_at) * 1000000)::bigint AS expires_at,
       (extract(epoch FROM accepted_at) * 1000000)::bigint AS accepted_at,
       (extract(epoch FROM revoked_at) * 1000000)::bigint AS revoked_at"
    };
}

const GET: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM invitations
WHERE /*tenant*/organization_id = $1 AND id = $2"
);

const LIST_PENDING: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM invitations
WHERE /*tenant*/organization_id = $1 AND accepted_at IS NULL AND revoked_at IS NULL
ORDER BY sent_at DESC, id"
);

const MEMBERSHIPS: &str = "\
SELECT invitation_id, business_unit_id, role
FROM invitation_memberships
WHERE /*tenant*/organization_id = $1 AND invitation_id = ANY($2)";

const REVOKE_PENDING_FOR_EMAIL: &str = "\
UPDATE invitations SET revoked_at = to_timestamp($3::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND email = $2
  AND accepted_at IS NULL AND revoked_at IS NULL";

const INSERT: &str = "\
INSERT INTO invitations (
    id, organization_id, email, org_role, invited_by, token_hash, created_at, sent_at, expires_at
) VALUES (
    $2, $1, $3, $4, $5, $6, to_timestamp($7::float8 / 1000000),
    to_timestamp($7::float8 / 1000000), to_timestamp($8::float8 / 1000000)
)";

// One statement for the whole list (spec §7.5, bounded work under the locks).
const INSERT_MEMBERSHIPS: &str = "\
INSERT INTO invitation_memberships (organization_id, invitation_id, business_unit_id, role)
SELECT $1, $2, unit, role FROM UNNEST($3::uuid[], $4::text[]) AS granted(unit, role)";

// The newest row of an address in any status: an index scan with a limit of one row on
// `invitations_address_history_idx` (ADR 0007 §2).
const NEWEST_FOR_ADDRESS: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM invitations
WHERE /*tenant*/organization_id = $1 AND email = $2
ORDER BY created_at DESC
LIMIT 1"
);

// The observed version rides in the statement itself (ADR 0007 §2 step 3): under READ COMMITTED
// a statement that waited on a locked row re-evaluates this `WHERE` on the committed version.
const RESEND_OBSERVED: &str = "\
UPDATE invitations
SET token_hash = $4, sent_at = to_timestamp($5::float8 / 1000000),
    expires_at = to_timestamp($6::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2 AND token_hash = $3
  AND accepted_at IS NULL AND revoked_at IS NULL";

const REVOKE_OBSERVED: &str = "\
UPDATE invitations SET revoked_at = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2 AND token_hash = $3
  AND accepted_at IS NULL AND revoked_at IS NULL";

const RESEND: &str = "\
UPDATE invitations
SET token_hash = $3, sent_at = to_timestamp($4::float8 / 1000000),
    expires_at = to_timestamp($5::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2 AND accepted_at IS NULL AND revoked_at IS NULL";

const REVOKE: &str = "\
UPDATE invitations SET revoked_at = to_timestamp($3::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2 AND accepted_at IS NULL AND revoked_at IS NULL";

const ACCEPT: &str = "\
UPDATE invitations SET accepted_at = to_timestamp($3::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2 AND token_hash = $4
  AND accepted_at IS NULL AND revoked_at IS NULL
  AND expires_at > to_timestamp($3::float8 / 1000000)";

fn read(row: &PgRow) -> Result<Invitation, DbError> {
    let role: String = row.try_get("org_role")?;
    let optional = |column: &str| -> Result<Option<Timestamp>, DbError> {
        let value: Option<i64> = row.try_get(column)?;
        Ok(value.map(from_micros))
    };
    Ok(Invitation {
        id: InvitationId::from_uuid(row.try_get("id")?),
        email: row.try_get("email")?,
        org_role: OrgRole::parse(&role).ok_or_else(|| unknown("org_role"))?,
        memberships: BTreeMap::new(),
        invited_by: UserId::from_uuid(row.try_get("invited_by")?),
        token_hash: {
            let hash: Vec<u8> = row.try_get("token_hash")?;
            hash.try_into().map_err(|_| unknown("token_hash"))?
        },
        created_at: from_micros(row.try_get("created_at")?),
        sent_at: from_micros(row.try_get("sent_at")?),
        expires_at: from_micros(row.try_get("expires_at")?),
        accepted_at: optional("accepted_at")?,
        revoked_at: optional("revoked_at")?,
    })
}

/// Fills in the memberships of `invitations`, all of the transaction's organization.
async fn with_memberships(
    tx: &mut TenantTx,
    mut invitations: Vec<Invitation>,
) -> Result<Vec<Invitation>, DbError> {
    if invitations.is_empty() {
        return Ok(invitations);
    }
    let organization_id = tx.organization_id();
    let ids: Vec<Uuid> = invitations.iter().map(|i| i.id.as_uuid()).collect();
    let rows = sqlx::query(&tenant_sql(MEMBERSHIPS))
        .bind(organization_id.as_uuid())
        .bind(&ids)
        .fetch_all(tx.conn())
        .await?;
    for row in rows {
        let id = InvitationId::from_uuid(row.try_get("invitation_id")?);
        let role: String = row.try_get("role")?;
        let role = BusinessUnitRole::parse(&role).ok_or_else(|| unknown("role"))?;
        let unit = BusinessUnitId::from_uuid(row.try_get("business_unit_id")?);
        if let Some(invitation) = invitations.iter_mut().find(|i| i.id == id) {
            invitation.memberships.insert(unit, role);
        }
    }
    Ok(invitations)
}

/// One invitation of the transaction's organization, in any state, or `None` (also for one of
/// another organization).
pub async fn get(tx: &mut TenantTx, id: InvitationId) -> Result<Option<Invitation>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(GET))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    let Some(invitation) = row.as_ref().map(read).transpose()? else {
        return Ok(None);
    };
    Ok(with_memberships(tx, vec![invitation]).await?.pop())
}

/// The pending invitations of the transaction's organization, newest first.
pub async fn list_pending(tx: &mut TenantTx) -> Result<Vec<Invitation>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(LIST_PENDING))
        .bind(organization_id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    let invitations = rows.iter().map(read).collect::<Result<Vec<_>, _>>()?;
    with_memberships(tx, invitations).await
}

/// Stores a new pending invitation, after revoking the pending invitation to the same address,
/// if any (a re-invitation replaces it, spec §7.5).
pub async fn create(tx: &mut TenantTx, new: &NewInvitation<'_>) -> Result<Invitation, DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(REVOKE_PENDING_FOR_EMAIL))
        .bind(organization_id.as_uuid())
        .bind(new.email)
        .bind(micros(new.now))
        .execute(tx.conn())
        .await?;
    insert(tx, new).await
}

/// Stores a new pending invitation and its memberships (two statements, whatever the number of
/// units), `created_at` and `sent_at` at `new.now`. A pending invitation to the same address
/// must already be revoked: the table allows one.
pub async fn insert(tx: &mut TenantTx, new: &NewInvitation<'_>) -> Result<Invitation, DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(INSERT)
        .bind(organization_id.as_uuid())
        .bind(new.id.as_uuid())
        .bind(new.email)
        .bind(new.org_role.as_str())
        .bind(new.invited_by.as_uuid())
        .bind(&new.token_hash[..])
        .bind(micros(new.now))
        .bind(micros(new.expires_at))
        .execute(tx.conn())
        .await?;
    if !new.memberships.is_empty() {
        let units: Vec<Uuid> = new.memberships.keys().map(|unit| unit.as_uuid()).collect();
        let roles: Vec<&str> = new.memberships.values().map(|role| role.as_str()).collect();
        sqlx::query(INSERT_MEMBERSHIPS)
            .bind(organization_id.as_uuid())
            .bind(new.id.as_uuid())
            .bind(&units)
            .bind(&roles)
            .execute(tx.conn())
            .await?;
    }
    get(tx, new.id).await?.ok_or_else(|| unknown("id"))
}

/// The newest invitation row of the transaction's organization for `email` (already
/// normalized), in any status, by `created_at`, without its memberships; `None` when the address
/// has no row. One index scan with a limit of one row, so an address with many revoked
/// invitations does not lengthen the organization lock.
pub async fn newest_for_address(
    tx: &mut TenantTx,
    email: &str,
) -> Result<Option<Invitation>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(NEWEST_FOR_ADDRESS))
        .bind(organization_id.as_uuid())
        .bind(email)
        .fetch_optional(tx.conn())
        .await?;
    row.as_ref().map(read).transpose()
}

/// Gives the pending invitation `id` whose token hash is still `observed` a new token, sent at
/// `sent_at` and valid until `expires_at`. `None` when no row matches: another writer resent,
/// replaced, revoked, or accepted it first. The match is part of the statement, so a row that
/// another transaction changed and committed meanwhile is not overwritten.
pub async fn resend_observed(
    tx: &mut TenantTx,
    id: InvitationId,
    observed: [u8; 32],
    new_hash: [u8; 32],
    sent_at: Timestamp,
    expires_at: Timestamp,
) -> Result<Option<Invitation>, DbError> {
    let organization_id = tx.organization_id();
    let result = sqlx::query(&tenant_sql(RESEND_OBSERVED))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(&observed[..])
        .bind(&new_hash[..])
        .bind(micros(sent_at))
        .bind(micros(expires_at))
        .execute(tx.conn())
        .await?;
    if result.rows_affected() == 0 {
        return Ok(None);
    }
    get(tx, id).await
}

/// Revokes the pending invitation `id` whose token hash is still `observed`. Returns whether a
/// row changed; `false` is a conflict, never a success.
pub async fn revoke_observed(
    tx: &mut TenantTx,
    id: InvitationId,
    observed: [u8; 32],
    now: Timestamp,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let result = sqlx::query(&tenant_sql(REVOKE_OBSERVED))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(&observed[..])
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Gives a pending invitation a new token, sent at `now` and valid until `expires_at`; the
/// previous token stops working. Returns the invitation after the change, or `None` when the
/// organization has no such pending invitation.
pub async fn resend(
    tx: &mut TenantTx,
    id: InvitationId,
    token_hash: [u8; 32],
    now: Timestamp,
    expires_at: Timestamp,
) -> Result<Option<Invitation>, DbError> {
    let organization_id = tx.organization_id();
    let result = sqlx::query(&tenant_sql(RESEND))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(&token_hash[..])
        .bind(micros(now))
        .bind(micros(expires_at))
        .execute(tx.conn())
        .await?;
    if result.rows_affected() == 0 {
        return Ok(None);
    }
    get(tx, id).await
}

/// Revokes a pending invitation at `now`. Returns whether it was pending.
pub async fn revoke(tx: &mut TenantTx, id: InvitationId, now: Timestamp) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let result = sqlx::query(&tenant_sql(REVOKE))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Marks a pending, unexpired invitation whose current token has `token_hash` accepted at
/// `now`. Returns whether it was; `false` when another request accepted, revoked, or resent it
/// first, or it expired.
pub async fn mark_accepted(
    tx: &mut TenantTx,
    id: InvitationId,
    token_hash: [u8; 32],
    now: Timestamp,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let result = sqlx::query(&tenant_sql(ACCEPT))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(micros(now))
        .bind(&token_hash[..])
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected() == 1)
}

#[derive(Debug, thiserror::Error)]
#[error("invitations.{0} holds a value this build does not know")]
struct UnknownValue(&'static str);

fn unknown(column: &'static str) -> DbError {
    DbError::Query(Box::new(UnknownValue(column)))
}
