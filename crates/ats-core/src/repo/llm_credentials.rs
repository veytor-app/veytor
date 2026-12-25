//! `llm_credentials`, read and changed through the caller's own tenant transaction. The key is
//! stored and returned only as ciphertext: encryption and decryption belong to
//! [`crate::llm_credentials`].

use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;

use crate::ai::ProviderKind;
use crate::config_version::Version;
use crate::db::DbError;
use crate::ids::UserId;
use crate::repo::{from_micros, micros, tenant_sql};
use crate::tenancy::TenantTx;

/// The stored configuration of the transaction's organization.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredLlmCredentials {
    pub provider: ProviderKind,
    pub base_url: Option<String>,
    pub model: String,
    pub embedding_model: Option<String>,
    /// The encrypted key, or `None` when none is stored.
    pub api_key_ciphertext: Option<Vec<u8>>,
    pub updated_at: Timestamp,
    pub updated_by: UserId,
    /// Rotated when the key or the endpoint changes.
    pub account_generation: uuid::Uuid,
}

impl StoredLlmCredentials {
    /// What a save compares with: it moves with every change of the configuration, and a
    /// replaced key rotates `account_generation`.
    pub fn version(&self) -> String {
        Version::new("veytor.llm-credentials.version")
            .value(self.provider.as_str())
            .optional(self.base_url.as_deref())
            .value(&self.model)
            .optional(self.embedding_model.as_deref())
            .value(self.account_generation.as_bytes())
            .finish()
    }
}

impl std::fmt::Debug for StoredLlmCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredLlmCredentials")
            .field("provider", &self.provider)
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("embedding_model", &self.embedding_model)
            .field("api_key_set", &self.api_key_ciphertext.is_some())
            .field("updated_at", &self.updated_at)
            .field("updated_by", &self.updated_by)
            .field("account_generation", &self.account_generation)
            .finish()
    }
}

/// What a save does with the stored key.
#[derive(Clone, PartialEq, Eq)]
pub enum KeyChange {
    /// Keep the stored key (or none).
    Keep,
    /// Store this ciphertext instead.
    Replace(Vec<u8>),
    /// Remove the stored key.
    Remove,
}

/// A complete configuration to store, already validated.
#[derive(Clone, PartialEq, Eq)]
pub struct NewLlmCredentials {
    pub provider: ProviderKind,
    pub base_url: Option<String>,
    pub model: String,
    pub embedding_model: Option<String>,
    pub api_key: KeyChange,
}

const GET: &str = "\
SELECT provider, base_url, model, embedding_model, api_key_ciphertext,
    (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at, updated_by,
    account_generation
FROM llm_credentials
WHERE /*tenant*/organization_id = $1";

const GET_FOR_SHARE: &str = "\
SELECT provider, base_url, model, embedding_model, api_key_ciphertext,
    (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at, updated_by,
    account_generation
FROM llm_credentials
WHERE /*tenant*/organization_id = $1
FOR SHARE";

/// The configuration fence (ADR 0012 section 1). A row lock cannot hold back the first save of an
/// organization, which has no row yet, so writers and fenced readers also take an advisory lock.
const FENCE_SHARED: &str = "\
SELECT pg_advisory_xact_lock_shared(hashtextextended('llm_credentials:' || $1::text, 0))";

const FENCE_EXCLUSIVE: &str = "\
SELECT pg_advisory_xact_lock(hashtextextended('llm_credentials:' || $1::text, 0))";

const UPSERT: &str = "\
INSERT INTO llm_credentials AS c
    (organization_id, provider, base_url, model, embedding_model, api_key_ciphertext,
     updated_at, updated_by)
VALUES ($1, $2, $3, $4, $5, CASE WHEN $6 THEN $7::bytea END,
    to_timestamp($8::float8 / 1000000), $9)
ON CONFLICT (organization_id) DO UPDATE SET
    provider = EXCLUDED.provider,
    base_url = EXCLUDED.base_url,
    model = EXCLUDED.model,
    embedding_model = EXCLUDED.embedding_model,
    api_key_ciphertext = CASE WHEN $6 THEN EXCLUDED.api_key_ciphertext ELSE c.api_key_ciphertext END,
    updated_at = EXCLUDED.updated_at,
    updated_by = EXCLUDED.updated_by,
    account_generation = CASE
        WHEN $6 OR c.provider IS DISTINCT FROM EXCLUDED.provider
            OR c.base_url IS DISTINCT FROM EXCLUDED.base_url
        THEN gen_random_uuid() ELSE c.account_generation END
WHERE /*tenant*/c.organization_id = $1
RETURNING provider, base_url, model, embedding_model, api_key_ciphertext,
    (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at, updated_by,
    account_generation";

const DELETE: &str = "\
DELETE FROM llm_credentials
WHERE /*tenant*/organization_id = $1";

/// Every query of this module, so a test can prove it ran each one (REL-01).
pub const QUERIES: [&str; 4] = [GET, GET_FOR_SHARE, UPSERT, DELETE];

fn stored(row: &PgRow) -> Result<StoredLlmCredentials, DbError> {
    let provider: String = row.try_get("provider")?;
    Ok(StoredLlmCredentials {
        provider: provider
            .parse()
            .map_err(|err| DbError::Query(Box::new(err)))?,
        base_url: row.try_get("base_url")?,
        model: row.try_get("model")?,
        embedding_model: row.try_get("embedding_model")?,
        api_key_ciphertext: row.try_get("api_key_ciphertext")?,
        updated_at: from_micros(row.try_get("updated_at")?),
        updated_by: UserId::from_uuid(row.try_get("updated_by")?),
        account_generation: row.try_get("account_generation")?,
    })
}

/// The transaction's organization's configuration, if it has one.
pub async fn get(tx: &mut TenantTx) -> Result<Option<StoredLlmCredentials>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(GET))
        .bind(organization_id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.as_ref().map(stored).transpose()
}

/// [`get`], holding back every change of the configuration until the transaction ends.
pub async fn get_for_share(tx: &mut TenantTx) -> Result<Option<StoredLlmCredentials>, DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(FENCE_SHARED)
        .bind(organization_id.as_uuid())
        .execute(tx.conn())
        .await?;
    let row = sqlx::query(&tenant_sql(GET_FOR_SHARE))
        .bind(organization_id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.as_ref().map(stored).transpose()
}

async fn fence(tx: &mut TenantTx) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(FENCE_EXCLUSIVE)
        .bind(organization_id.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Stores the transaction's organization's configuration, replacing any previous one. Returns
/// the stored row.
pub async fn save(
    tx: &mut TenantTx,
    credentials: &NewLlmCredentials,
    updated_by: UserId,
    now: Timestamp,
) -> Result<StoredLlmCredentials, DbError> {
    let organization_id = tx.organization_id();
    let (replace, ciphertext) = match &credentials.api_key {
        KeyChange::Keep => (false, None),
        KeyChange::Replace(ciphertext) => (true, Some(ciphertext.as_slice())),
        KeyChange::Remove => (true, None),
    };
    fence(tx).await?;
    let row = sqlx::query(&tenant_sql(UPSERT))
        .bind(organization_id.as_uuid())
        .bind(credentials.provider.as_str())
        .bind(credentials.base_url.as_deref())
        .bind(&credentials.model)
        .bind(credentials.embedding_model.as_deref())
        .bind(replace)
        .bind(ciphertext)
        .bind(micros(now))
        .bind(updated_by.as_uuid())
        .fetch_one(tx.conn())
        .await?;
    stored(&row)
}

/// Removes the transaction's organization's configuration. Returns whether one existed.
pub async fn delete(tx: &mut TenantTx) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    fence(tx).await?;
    let result = sqlx::query(&tenant_sql(DELETE))
        .bind(organization_id.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected() > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_query_filters_by_the_tenant() {
        for query in QUERIES {
            assert!(query.contains("/*tenant*/"), "{query}");
        }
    }
}
