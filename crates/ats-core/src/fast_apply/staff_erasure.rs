//! Staff erasure of one person's unconfirmed submissions, across the units of an organization
//! (career-site-and-fast-apply §5.7; ADR 0014 A1).
//!
//! The session and the user's organization-wide grant are checked before any submission is
//! looked up, again after the intake cutoff lock, and again in a final phase that serializes with
//! every writer that revokes or reduces that authorization. The session and user rows are held
//! `FOR KEY SHARE`, which no revocation waits for.

use std::collections::BTreeMap;

use jiff::Timestamp;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{ContactKeyKind, dispose, intake};
use crate::ai::Clock;
use crate::auth::OrgRole;
use crate::auth::permissions::{OrgPermission, Permissions};
use crate::auth::sessions::SessionPrincipal;
use crate::candidates::identity::{DigestKeys, ProofKind};
use crate::db::DbError;
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::repo::{self, from_micros, tenant_sql};
use crate::tenancy::{TenantScope, TenantTx};

#[derive(Debug, thiserror::Error)]
pub enum StaffErasureError {
    /// The session is gone, revoked, expired, or its user is not active.
    #[error("the session is not valid")]
    Unauthenticated,
    #[error("organization-wide privacy.manage is required")]
    Forbidden,
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<sqlx::Error> for StaffErasureError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(error.into())
    }
}

const AUTHORIZATION: &str = "\
SELECT (extract(epoch FROM s.revoked_at) * 1000000)::bigint AS revoked_at,
       (extract(epoch FROM s.idle_expires_at) * 1000000)::bigint AS idle_expires_at,
       (extract(epoch FROM s.absolute_expires_at) * 1000000)::bigint AS absolute_expires_at,
       u.org_role, u.status
FROM sessions s
JOIN users u ON u.organization_id = s.organization_id AND u.id = s.user_id
WHERE /*tenant*/s.organization_id = $1 AND s.id = $2 AND s.user_id = $3
FOR KEY SHARE";

const ORGANIZATION: &str = "SELECT id FROM organizations WHERE id = $1 FOR KEY SHARE";

const SELECTED: &str = "SELECT id FROM application_submissions
WHERE /*tenant*/organization_id = $1 AND confirmed_at IS NULL
  AND contact_key_kind = 'email' AND contact_key_digest = $2
ORDER BY id
FOR UPDATE";

/// Reads the session and the user with a fresh statement and judges them at the current time.
async fn authorize(
    tx: &mut TenantTx,
    session: &SessionPrincipal,
    clock: &dyn Clock,
) -> Result<(), StaffErasureError> {
    let row = sqlx::query(&tenant_sql(AUTHORIZATION))
        .bind(tx.organization_id().as_uuid())
        .bind(session.session_id().as_uuid())
        .bind(session.user_id().as_uuid())
        .fetch_optional(tx.conn())
        .await?
        .ok_or(StaffErasureError::Unauthenticated)?;
    let now: Timestamp = clock.now();
    let revoked: Option<i64> = row.try_get("revoked_at")?;
    let status: String = row.try_get("status")?;
    if repo::sessions::revoked_or_expired(
        revoked.map(from_micros),
        from_micros(row.try_get("idle_expires_at")?),
        from_micros(row.try_get("absolute_expires_at")?),
        now,
    ) || status != "active"
    {
        return Err(StaffErasureError::Unauthenticated);
    }
    let role: String = row.try_get("org_role")?;
    let granted = OrgRole::parse(&role).is_some_and(|role| {
        Permissions::for_user(role, &BTreeMap::new()).has(OrgPermission::PrivacyManage)
    });
    if granted {
        Ok(())
    } else {
        Err(StaffErasureError::Forbidden)
    }
}

/// What one erasure request names.
pub struct StaffErasure<'a> {
    pub session: &'a SessionPrincipal,
    /// The normalized email.
    pub email: &'a str,
    pub trace_id: Option<TraceId>,
}

/// Deletes the unconfirmed submissions made under the email, and returns how many. Phone
/// submissions are never selected.
pub async fn erase(
    pool: &PgPool,
    keys: &DigestKeys,
    clock: &dyn Clock,
    request: StaffErasure<'_>,
) -> Result<u64, StaffErasureError> {
    let session = request.session;
    let organization = session.organization_id();
    let scope = TenantScope::new(organization);
    let mut tx = TenantTx::begin_read_committed(pool, &scope).await?;
    authorize(&mut tx, session, clock).await?;
    let digest = keys
        .proof_key_digest(organization, ProofKind::Email, request.email)
        .to_array();
    intake::lock_cutoff(&mut tx, ContactKeyKind::Email, &digest).await?;
    authorize(&mut tx, session, clock).await?;
    let selected: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(SELECTED))
        .bind(organization.as_uuid())
        .bind(&digest[..])
        .fetch_all(tx.conn())
        .await?;
    // The final phase (ADR 0014 A1): the advisory lock before the organization row.
    repo::authorization::share_user(&mut tx, session.user_id()).await?;
    sqlx::query(ORGANIZATION)
        .bind(organization.as_uuid())
        .execute(tx.conn())
        .await?;
    authorize(&mut tx, session, clock).await?;
    let now = clock.now();
    for &id in &selected {
        dispose::unconfirmed(&mut tx, id, now).await?;
    }
    let deleted = selected.len() as u64;
    repo::audit_logs::append(
        &mut tx,
        &NewAuditEntry {
            business_unit_id: None,
            actor: Actor::User(session.user_id()),
            subject: Subject::Organization(organization),
            event: AuditEvent::ApplicationSubmissionsErased { count: deleted },
            trace_id: request.trace_id,
            occurred_at: now,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(deleted)
}
