//! `sessions`, changed through the caller's own tenant transaction. Looking a session up by its
//! token happens before the tenant is known, in system scope ([`crate::auth::sessions`]).

use jiff::Timestamp;

use crate::db::DbError;
use crate::ids::{SessionId, UserId};
use crate::repo::{from_micros, micros, tenant_sql};
use crate::tenancy::TenantTx;

/// A session to store. Only the SHA-256 of its token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewSession {
    pub id: SessionId,
    pub user_id: UserId,
    pub token_hash: [u8; 32],
    pub created_at: Timestamp,
    pub idle_expires_at: Timestamp,
    pub absolute_expires_at: Timestamp,
}

const INSERT: &str = "\
INSERT INTO sessions (
    id, organization_id, user_id, token_hash, created_at, last_seen_at, idle_expires_at,
    absolute_expires_at
) VALUES (
    $2, $1, $3, $4, to_timestamp($5::float8 / 1000000), to_timestamp($5::float8 / 1000000),
    to_timestamp($6::float8 / 1000000), to_timestamp($7::float8 / 1000000)
)";

const REVOKE: &str = "\
UPDATE sessions SET revoked_at = to_timestamp($3::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2 AND revoked_at IS NULL";

const REVOKE_FOR_USER: &str = "\
UPDATE sessions SET revoked_at = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND user_id = $2
  AND ($3::uuid IS NULL OR id <> $3) AND revoked_at IS NULL";

/// Stores a new session of a user of the transaction's organization.
pub async fn create(tx: &mut TenantTx, session: &NewSession) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(INSERT)
        .bind(organization_id.as_uuid())
        .bind(session.id.as_uuid())
        .bind(session.user_id.as_uuid())
        .bind(&session.token_hash[..])
        .bind(micros(session.created_at))
        .bind(micros(session.idle_expires_at))
        .bind(micros(session.absolute_expires_at))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Revokes one session of the transaction's organization at `now`: sets its
/// `revoked_at` flag (ADR 0003 §2, ADR 0014 A1) and never deletes the row.
/// Returns whether the session was live and is now revoked.
pub async fn revoke(tx: &mut TenantTx, id: SessionId, now: Timestamp) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let result = sqlx::query(&tenant_sql(REVOKE))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Revokes every live session of one user of the transaction's organization at
/// `now`, except `keep` when it is set. Returns how many sessions were newly
/// revoked. The row stays until the purge deletes it.
pub async fn revoke_for_user(
    tx: &mut TenantTx,
    user_id: UserId,
    keep: Option<SessionId>,
    now: Timestamp,
) -> Result<u64, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query(&tenant_sql(REVOKE_FOR_USER))
        .bind(organization_id.as_uuid())
        .bind(user_id.as_uuid())
        .bind(keep.map(SessionId::as_uuid))
        .bind(micros(now))
        .execute(tx.conn())
        .await?
        .rows_affected())
}

/// Whether a session with these times has been revoked or has passed its idle or absolute
/// expiry at `now`: every session reader answers such a session as absent, on any clock
/// reading (ADR 0003 §2).
pub fn revoked_or_expired(
    revoked_at: Option<Timestamp>,
    idle_expires_at: Timestamp,
    absolute_expires_at: Timestamp,
    now: Timestamp,
) -> bool {
    revoked_at.is_some() || now >= idle_expires_at || now >= absolute_expires_at
}

/// A session's times, read with its row locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionTimes {
    pub user_id: UserId,
    pub created_at: Timestamp,
    pub last_seen_at: Timestamp,
    pub idle_expires_at: Timestamp,
    pub absolute_expires_at: Timestamp,
    /// When the session was revoked, if it was.
    pub revoked_at: Option<Timestamp>,
}

impl SessionTimes {
    /// Whether this session has been revoked or has passed its idle or absolute expiry at
    /// `now` ([`revoked_or_expired`]).
    pub fn revoked_or_expired(&self, now: Timestamp) -> bool {
        revoked_or_expired(
            self.revoked_at,
            self.idle_expires_at,
            self.absolute_expires_at,
            now,
        )
    }
}

macro_rules! session_times {
    ($lock:literal) => {
        concat!(
            "SELECT user_id,
       (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
       (extract(epoch FROM last_seen_at) * 1000000)::bigint AS last_seen_at,
       (extract(epoch FROM idle_expires_at) * 1000000)::bigint AS idle_expires_at,
       (extract(epoch FROM absolute_expires_at) * 1000000)::bigint AS absolute_expires_at,
       (extract(epoch FROM revoked_at) * 1000000)::bigint AS revoked_at
FROM sessions
WHERE /*tenant*/organization_id = $1 AND id = $2
",
            $lock
        )
    };
}

const LOCK_TIMES: &str = session_times!("FOR NO KEY UPDATE");

const SHARE_TIMES: &str = session_times!("FOR SHARE");

const EXTEND_FORWARD: &str = "\
UPDATE sessions
SET last_seen_at = greatest(last_seen_at, to_timestamp($3::float8 / 1000000)),
    idle_expires_at = greatest(idle_expires_at, to_timestamp($4::float8 / 1000000))
WHERE /*tenant*/organization_id = $1 AND id = $2 AND revoked_at IS NULL";

async fn times(
    tx: &mut TenantTx,
    query: &'static str,
    id: SessionId,
) -> Result<Option<SessionTimes>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(query))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.map(|row| {
        use sqlx::Row;
        Ok(SessionTimes {
            user_id: UserId::from_uuid(row.try_get("user_id")?),
            created_at: from_micros(row.try_get("created_at")?),
            last_seen_at: from_micros(row.try_get("last_seen_at")?),
            idle_expires_at: from_micros(row.try_get("idle_expires_at")?),
            absolute_expires_at: from_micros(row.try_get("absolute_expires_at")?),
            revoked_at: row
                .try_get::<Option<i64>, _>("revoked_at")?
                .map(from_micros),
        })
    })
    .transpose()
    .map_err(|err: sqlx::Error| err.into())
}

/// Locks a session of the transaction's organization `FOR NO KEY UPDATE`, as an update of its
/// row does, and reads its times. `None` when it does not exist.
pub async fn lock_times(tx: &mut TenantTx, id: SessionId) -> Result<Option<SessionTimes>, DbError> {
    times(tx, LOCK_TIMES, id).await
}

/// Locks a session of the transaction's organization `FOR SHARE` and reads its times: a sign-out,
/// a password change, or an activity write of that session waits until the transaction ends
/// (ADR 0007 §1). `None` when it does not exist.
pub async fn share_times(
    tx: &mut TenantTx,
    id: SessionId,
) -> Result<Option<SessionTimes>, DbError> {
    times(tx, SHARE_TIMES, id).await
}

/// Moves a session's `last_seen_at` to `now` and its idle expiry to `idle_expires_at`, each only
/// forward. Lock the row with [`lock_times`] first.
pub async fn extend_forward(
    tx: &mut TenantTx,
    id: SessionId,
    now: Timestamp,
    idle_expires_at: Timestamp,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(EXTEND_FORWARD))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(micros(now))
        .bind(micros(idle_expires_at))
        .execute(tx.conn())
        .await?;
    Ok(())
}
