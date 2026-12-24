//! `api_keys`, read and changed through the caller's own tenant transaction (spec §7.7).
//!
//! Only the SHA-256 of a key's secret is stored, and no function here returns it.

use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;

use crate::auth::api_keys::{ApiKeyToken, GrantRole, StoredGrant, display_prefix};
use crate::auth::permissions::ApiKeyGrant;
use crate::db::DbError;
use crate::ids::{ApiKeyId, BusinessUnitId, UserId};
use crate::repo::{from_micros, micros, tenant_sql};
use crate::tenancy::TenantTx;

/// An API key of the caller's organization, without its secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiKey {
    pub id: ApiKeyId,
    pub name: String,
    /// `tlv_<key_id>`: identifies the key and cannot authenticate.
    pub display_prefix: String,
    /// As stored. [`StoredGrant::supported`] says whether it is a grant of spec §5.5.
    pub grant: StoredGrant,
    pub created_by: UserId,
    pub created_at: Timestamp,
    pub last_used_at: Option<Timestamp>,
    pub expires_at: Option<Timestamp>,
    pub revoked_at: Option<Timestamp>,
    /// The unit's inbound relay key (resume matching spec §7.4). Set at creation only.
    pub inbound_email_relay: bool,
}

/// A key to store. `name` is already validated; the unit of `grant` is already known to belong
/// to the transaction's organization.
#[derive(Debug)]
pub struct NewApiKey<'a> {
    pub id: ApiKeyId,
    pub token: &'a ApiKeyToken,
    pub name: &'a str,
    pub grant: ApiKeyGrant,
    pub created_by: UserId,
    pub now: Timestamp,
    pub expires_at: Option<Timestamp>,
}

macro_rules! select_key {
    ($rest:literal) => {
        concat!(
            "SELECT id, name, key_id, grant_role, business_unit_id, created_by, inbound_email_relay,
       (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
       (extract(epoch FROM last_used_at) * 1000000)::bigint AS last_used_at,
       (extract(epoch FROM expires_at) * 1000000)::bigint AS expires_at,
       (extract(epoch FROM revoked_at) * 1000000)::bigint AS revoked_at
FROM api_keys
",
            $rest
        )
    };
}

const GET: &str =
    select_key!("WHERE /*tenant*/organization_id = $1 AND id = $2 AND kind = 'organization'");

const LOCK: &str = select_key!(
    "WHERE /*tenant*/organization_id = $1 AND id = $2 AND kind = 'organization'
FOR UPDATE"
);

const SHARE: &str = select_key!(
    "WHERE /*tenant*/organization_id = $1 AND id = $2 AND kind = 'organization'
FOR SHARE"
);

const LIST: &str = select_key!(
    "WHERE /*tenant*/organization_id = $1 AND kind = 'organization'
ORDER BY created_at DESC, id"
);

const NAME_TAKEN: &str = "\
SELECT EXISTS (
    SELECT 1 FROM api_keys
    WHERE /*tenant*/organization_id = $1 AND name = $2 AND revoked_at IS NULL
      AND kind = 'organization'
)";

const INSERT: &str = "\
INSERT INTO api_keys (
    id, organization_id, key_id, secret_hash, name, grant_role, business_unit_id, created_by,
    created_at, expires_at
) VALUES (
    $2, $1, $3, $4, $5, $6, $7, $8, to_timestamp($9::float8 / 1000000),
    to_timestamp($10::float8 / 1000000)
)";

const REVOKE: &str = "\
UPDATE api_keys SET revoked_at = to_timestamp($3::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2 AND revoked_at IS NULL
  AND kind = 'organization'";

const RELAY_TAKEN: &str = "\
SELECT EXISTS (
    SELECT 1 FROM api_keys
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND revoked_at IS NULL
      AND inbound_email_relay
)";

const MARK_RELAY: &str = "\
UPDATE api_keys SET inbound_email_relay = true
WHERE /*tenant*/organization_id = $1 AND id = $2 AND kind = 'organization'";

fn read(row: &PgRow) -> Result<ApiKey, DbError> {
    let optional = |column: &str| -> Result<Option<Timestamp>, DbError> {
        let value: Option<i64> = row.try_get(column)?;
        Ok(value.map(from_micros))
    };
    let role: String = row.try_get("grant_role")?;
    let unit: Option<uuid::Uuid> = row.try_get("business_unit_id")?;
    let key_id: String = row.try_get("key_id")?;
    Ok(ApiKey {
        id: ApiKeyId::from_uuid(row.try_get("id")?),
        name: row.try_get("name")?,
        display_prefix: display_prefix(&key_id),
        grant: StoredGrant {
            role: GrantRole::parse(&role).ok_or_else(|| unknown("grant_role"))?,
            business_unit_id: unit.map(BusinessUnitId::from_uuid),
        },
        created_by: UserId::from_uuid(row.try_get("created_by")?),
        created_at: from_micros(row.try_get("created_at")?),
        last_used_at: optional("last_used_at")?,
        expires_at: optional("expires_at")?,
        revoked_at: optional("revoked_at")?,
        inbound_email_relay: row.try_get("inbound_email_relay")?,
    })
}

#[derive(Debug, thiserror::Error)]
#[error("api_keys.{0} holds a value this build does not know")]
struct UnknownValue(&'static str);

fn unknown(column: &'static str) -> DbError {
    DbError::Query(Box::new(UnknownValue(column)))
}

async fn fetch_one(
    tx: &mut TenantTx,
    query: &'static str,
    id: ApiKeyId,
) -> Result<Option<ApiKey>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(query))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.as_ref().map(read).transpose()
}

/// One key of the transaction's organization, revoked or not, or `None` (also for a key of
/// another organization).
pub async fn get(tx: &mut TenantTx, id: ApiKeyId) -> Result<Option<ApiKey>, DbError> {
    fetch_one(tx, GET, id).await
}

/// [`get`] with the key's row locked `FOR UPDATE` until the transaction ends (ADR 0007 §1).
pub async fn lock(tx: &mut TenantTx, id: ApiKeyId) -> Result<Option<ApiKey>, DbError> {
    fetch_one(tx, LOCK, id).await
}

/// [`get`] with the key's row locked `FOR SHARE` until the transaction ends: the caller of a
/// team write re-reads its own key this way (ADR 0007 §1). A revocation takes the row `FOR
/// UPDATE`, so it either committed before this read or waits for the transaction to end; the
/// usage write claims the row `SKIP LOCKED`, so it never waits for this lock.
pub async fn share(tx: &mut TenantTx, id: ApiKeyId) -> Result<Option<ApiKey>, DbError> {
    fetch_one(tx, SHARE, id).await
}

/// Every key of the transaction's organization, revoked ones too, newest first.
pub async fn list(tx: &mut TenantTx) -> Result<Vec<ApiKey>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(LIST))
        .bind(organization_id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    rows.iter().map(read).collect()
}

/// Whether a key of the transaction's organization that is not revoked has this name.
pub async fn name_taken(tx: &mut TenantTx, name: &str) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(NAME_TAKEN))
        .bind(organization_id.as_uuid())
        .bind(name)
        .fetch_one(tx.conn())
        .await?)
}

/// Whether the unit has a relay key that is not revoked.
pub async fn relay_taken(tx: &mut TenantTx, unit: BusinessUnitId) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(RELAY_TAKEN))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .fetch_one(tx.conn())
        .await?)
}

/// Makes a key created in this transaction its unit's inbound relay key.
pub async fn mark_relay(tx: &mut TenantTx, id: ApiKeyId) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(MARK_RELAY))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Stores a new key: its key ID and the SHA-256 of its secret, never the secret.
pub async fn create(tx: &mut TenantTx, new: &NewApiKey<'_>) -> Result<ApiKey, DbError> {
    let organization_id = tx.organization_id();
    let grant = StoredGrant::from(new.grant);
    sqlx::query(INSERT)
        .bind(organization_id.as_uuid())
        .bind(new.id.as_uuid())
        .bind(new.token.key_id())
        .bind(&new.token.secret_hash()[..])
        .bind(new.name)
        .bind(grant.role.as_str())
        .bind(grant.business_unit_id.map(BusinessUnitId::as_uuid))
        .bind(new.created_by.as_uuid())
        .bind(micros(new.now))
        .bind(new.expires_at.map(micros))
        .execute(tx.conn())
        .await?;
    get(tx, new.id).await?.ok_or_else(|| unknown("id"))
}

/// Revokes a key of the transaction's organization at `now`. Returns whether it changed.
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
