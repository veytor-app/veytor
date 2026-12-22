//! The MCP keys of `api_keys` (`kind = 'mcp'`, ADR 0020 B1), read and changed through a tenant
//! transaction. Every statement filters the kind, so an organization key is never touched here,
//! as [`crate::repo::api_keys`] never touches an MCP key.

use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;

use crate::auth::api_keys::{ApiKeyToken, display_prefix};
use crate::db::DbError;
use crate::ids::{ApiKeyId, UserId};
use crate::repo::{from_micros, micros, tenant_sql};
use crate::tenancy::TenantTx;

/// An MCP key without its secret, with the name of the user it acts as.
#[derive(Clone, PartialEq, Eq)]
pub struct McpKey {
    pub id: ApiKeyId,
    pub user_id: UserId,
    /// Personal data: never log it.
    pub user_display_name: String,
    pub name: String,
    pub display_prefix: String,
    pub created_at: Timestamp,
    pub last_used_at: Option<Timestamp>,
    pub expires_at: Timestamp,
    pub revoked_at: Option<Timestamp>,
}

impl std::fmt::Debug for McpKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpKey")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .finish_non_exhaustive()
    }
}

/// A position in the newest-first list of keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyPosition {
    pub created_at: Timestamp,
    pub id: ApiKeyId,
}

macro_rules! select_key {
    ($rest:literal) => {
        concat!(
            "SELECT k.id, k.user_id, u.display_name, k.name, k.key_id,
       (extract(epoch FROM k.created_at) * 1000000)::bigint AS created_at,
       (extract(epoch FROM k.last_used_at) * 1000000)::bigint AS last_used_at,
       (extract(epoch FROM k.expires_at) * 1000000)::bigint AS expires_at,
       (extract(epoch FROM k.revoked_at) * 1000000)::bigint AS revoked_at
FROM api_keys k
JOIN users u ON u.organization_id = k.organization_id AND u.id = k.user_id
",
            $rest
        )
    };
}

const GET: &str =
    select_key!("WHERE /*tenant*/k.organization_id = $1 AND k.id = $2 AND k.kind = 'mcp'");

const LOCK: &str = select_key!(
    "WHERE /*tenant*/k.organization_id = $1 AND k.id = $2 AND k.kind = 'mcp'
FOR UPDATE OF k"
);

const LIST_FOR_USER: &str = select_key!(
    "WHERE /*tenant*/k.organization_id = $1 AND k.user_id = $2 AND k.kind = 'mcp'
ORDER BY k.created_at DESC, k.id DESC"
);

const PAGE: &str = select_key!(
    "WHERE /*tenant*/k.organization_id = $1 AND k.kind = 'mcp'
  AND ($2::bigint IS NULL OR (k.created_at, k.id) < (to_timestamp($2::float8 / 1000000), $3::uuid))
ORDER BY k.created_at DESC, k.id DESC
LIMIT $4"
);

const COUNT_LIVE: &str = "\
SELECT count(*) FROM api_keys
WHERE /*tenant*/organization_id = $1 AND user_id = $2 AND kind = 'mcp'
  AND revoked_at IS NULL AND expires_at > to_timestamp($3::float8 / 1000000)";

const INSERT: &str = "\
INSERT INTO api_keys (
    id, organization_id, key_id, secret_hash, name, kind, scopes, user_id, created_by,
    created_at, expires_at
) VALUES (
    $2, $1, $3, $4, $5, 'mcp', '{mcp:invoke}', $6, $6,
    to_timestamp($7::float8 / 1000000), to_timestamp($8::float8 / 1000000)
)";

const REVOKE: &str = "\
UPDATE api_keys SET revoked_at = to_timestamp($3::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2 AND kind = 'mcp' AND revoked_at IS NULL";

/// Every unrevoked key, whatever its expiry: a server whose clock lags must not accept a key
/// after an account recovery committed (ADR 0020 B1).
const REVOKE_ALL_FOR_USER: &str = "\
UPDATE api_keys SET revoked_at = to_timestamp($3::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND user_id = $2 AND kind = 'mcp' AND revoked_at IS NULL
RETURNING id";

fn read(row: &PgRow) -> Result<McpKey, DbError> {
    let optional = |column: &str| -> Result<Option<Timestamp>, DbError> {
        let value: Option<i64> = row.try_get(column)?;
        Ok(value.map(from_micros))
    };
    let key_id: String = row.try_get("key_id")?;
    Ok(McpKey {
        id: ApiKeyId::from_uuid(row.try_get("id")?),
        user_id: UserId::from_uuid(row.try_get("user_id")?),
        user_display_name: row.try_get("display_name")?,
        name: row.try_get("name")?,
        display_prefix: display_prefix(&key_id),
        created_at: from_micros(row.try_get("created_at")?),
        last_used_at: optional("last_used_at")?,
        expires_at: from_micros(row.try_get("expires_at")?),
        revoked_at: optional("revoked_at")?,
    })
}

async fn fetch_one(
    tx: &mut TenantTx,
    query: &'static str,
    id: ApiKeyId,
) -> Result<Option<McpKey>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(query))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.as_ref().map(read).transpose()
}

/// One MCP key of the transaction's organization, revoked or not.
pub async fn get(tx: &mut TenantTx, id: ApiKeyId) -> Result<Option<McpKey>, DbError> {
    fetch_one(tx, GET, id).await
}

/// [`get`] with the key's row locked `FOR UPDATE`.
pub async fn lock(tx: &mut TenantTx, id: ApiKeyId) -> Result<Option<McpKey>, DbError> {
    fetch_one(tx, LOCK, id).await
}

/// The user's keys, revoked and expired ones too, newest first.
pub async fn list_for_user(tx: &mut TenantTx, user_id: UserId) -> Result<Vec<McpKey>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(LIST_FOR_USER))
        .bind(organization_id.as_uuid())
        .bind(user_id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    rows.iter().map(read).collect()
}

/// Up to `limit` keys of the organization after `after`, newest first.
pub async fn page(
    tx: &mut TenantTx,
    after: Option<KeyPosition>,
    limit: u32,
) -> Result<Vec<McpKey>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(PAGE))
        .bind(organization_id.as_uuid())
        .bind(after.map(|position| micros(position.created_at)))
        .bind(after.map(|position| position.id.as_uuid()))
        .bind(i64::from(limit))
        .fetch_all(tx.conn())
        .await?;
    rows.iter().map(read).collect()
}

/// How many of the user's keys are neither revoked nor expired at `now`.
pub async fn count_live(
    tx: &mut TenantTx,
    user_id: UserId,
    now: Timestamp,
) -> Result<i64, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(COUNT_LIVE))
        .bind(organization_id.as_uuid())
        .bind(user_id.as_uuid())
        .bind(micros(now))
        .fetch_one(tx.conn())
        .await?)
}

/// Stores a new key of `user_id`: its key ID and the SHA-256 of its secret, never the secret.
pub async fn create(
    tx: &mut TenantTx,
    id: ApiKeyId,
    token: &ApiKeyToken,
    name: &str,
    user_id: UserId,
    now: Timestamp,
    expires_at: Timestamp,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(INSERT))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(token.key_id())
        .bind(&token.secret_hash()[..])
        .bind(name)
        .bind(user_id.as_uuid())
        .bind(micros(now))
        .bind(micros(expires_at))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Revokes one key at `now`. Returns whether it changed.
pub async fn revoke(tx: &mut TenantTx, id: ApiKeyId, now: Timestamp) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let result = sqlx::query(&tenant_sql(REVOKE))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Revokes every unrevoked key of `user_id` at `now`, and returns their IDs.
pub async fn revoke_all_for_user(
    tx: &mut TenantTx,
    user_id: UserId,
    now: Timestamp,
) -> Result<Vec<ApiKeyId>, DbError> {
    let organization_id = tx.organization_id();
    let ids: Vec<uuid::Uuid> = sqlx::query_scalar(&tenant_sql(REVOKE_ALL_FOR_USER))
        .bind(organization_id.as_uuid())
        .bind(user_id.as_uuid())
        .bind(micros(now))
        .fetch_all(tx.conn())
        .await?;
    Ok(ids.into_iter().map(ApiKeyId::from_uuid).collect())
}
