//! Tenant-scoped storage for organization OIDC configurations.

use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;

use crate::auth::sso::{OidcConfiguration, client_secret_context};
use crate::config_version::Version;
use crate::db::DbError;
use crate::ids::{OrganizationId, UserId};
use crate::repo::{from_micros, micros, tenant_sql};
use crate::secret::Secret;
use crate::secrets::{DecryptError, EncryptError, SecretKeys};
use crate::tenancy::TenantTx;
use zeroize::Zeroizing;

/// An organization's stored OIDC provider configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredConfiguration {
    pub issuer: String,
    pub client_id: String,
    pub allowed_email_domains: Vec<String>,
    pub enabled: bool,
    pub updated_at: Timestamp,
    pub updated_by: UserId,
    client_secret_ciphertext: Secret<Vec<u8>>,
}

impl StoredConfiguration {
    /// What a save compares with. The ciphertext is new for every stored secret.
    pub fn version(&self) -> String {
        self.allowed_email_domains
            .iter()
            .fold(
                Version::new("veytor.sso-configuration.version")
                    .value(&self.issuer)
                    .value(&self.client_id)
                    .value([u8::from(self.enabled)])
                    .value(self.client_secret_ciphertext.expose()),
                Version::value,
            )
            .finish()
    }

    /// Whether saving `configuration` would change nothing: it carries no secret and every
    /// member equals the stored one.
    pub fn is_unchanged_by(&self, configuration: &OidcConfiguration) -> bool {
        configuration.client_secret.is_none()
            && self.issuer == configuration.issuer
            && self.client_id == configuration.client_id
            && self.allowed_email_domains == configuration.allowed_email_domains
            && self.enabled == configuration.enabled
    }

    /// Decrypts the secret for this organization, for use by the OIDC provider.
    pub fn client_secret(
        &self,
        keys: &SecretKeys,
        organization_id: OrganizationId,
    ) -> Result<Secret<Zeroizing<Vec<u8>>>, DecryptError> {
        keys.decrypt(
            self.client_secret_ciphertext.expose(),
            &client_secret_context(organization_id),
        )
    }
}

/// A configuration write that did not commit.
#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    #[error("the server has no secret encryption keys")]
    EncryptionNotConfigured,
    #[error("the provider identity needs its own client secret")]
    SecretRequired,
    #[error(transparent)]
    Encryption(#[from] EncryptError),
    #[error(transparent)]
    Database(#[from] DbError),
}

const GET: &str = "
SELECT issuer, client_id, client_secret_ciphertext, allowed_email_domains, enabled,
    (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at, updated_by
FROM sso_oidc_configurations
WHERE /*tenant*/organization_id = $1";

const SAVE_WITH_SECRET: &str = "
INSERT INTO sso_oidc_configurations AS c
    (organization_id, issuer, client_id, allowed_email_domains, enabled, updated_at,
     updated_by, client_secret_ciphertext)
VALUES ($1, $2, $3, $4, $5, to_timestamp($6::float8 / 1000000), $7, $8)
ON CONFLICT (organization_id) DO UPDATE SET
    issuer = EXCLUDED.issuer,
    client_id = EXCLUDED.client_id,
    allowed_email_domains = EXCLUDED.allowed_email_domains,
    enabled = EXCLUDED.enabled,
    updated_at = EXCLUDED.updated_at,
    updated_by = EXCLUDED.updated_by,
    client_secret_ciphertext = EXCLUDED.client_secret_ciphertext
WHERE /*tenant*/c.organization_id = $1
RETURNING issuer, client_id, client_secret_ciphertext, allowed_email_domains, enabled,
    (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at, updated_by";

const SAVE_KEEPING_SECRET: &str = "
UPDATE sso_oidc_configurations
SET allowed_email_domains = $4, enabled = $5, updated_at = to_timestamp($6::float8 / 1000000),
    updated_by = $7
WHERE /*tenant*/organization_id = $1 AND issuer = $2 AND client_id = $3
RETURNING issuer, client_id, client_secret_ciphertext, allowed_email_domains, enabled,
    (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at, updated_by";

const DELETE: &str = "
DELETE FROM sso_oidc_configurations
WHERE /*tenant*/organization_id = $1";

/// Operations tracked by the tenant isolation tests.
pub const QUERIES: [&str; 4] = [GET, SAVE_WITH_SECRET, SAVE_KEEPING_SECRET, DELETE];

pub(crate) fn stored(row: &PgRow) -> Result<StoredConfiguration, DbError> {
    Ok(StoredConfiguration {
        issuer: row.try_get("issuer")?,
        client_id: row.try_get("client_id")?,
        allowed_email_domains: row.try_get("allowed_email_domains")?,
        enabled: row.try_get("enabled")?,
        updated_at: from_micros(row.try_get("updated_at")?),
        updated_by: UserId::from_uuid(row.try_get("updated_by")?),
        client_secret_ciphertext: Secret::new(row.try_get("client_secret_ciphertext")?),
    })
}

/// Read the transaction's configuration.
pub async fn get(tx: &mut TenantTx) -> Result<Option<StoredConfiguration>, DbError> {
    let row = sqlx::query(&tenant_sql(GET))
        .bind(tx.organization_id().as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.as_ref().map(stored).transpose()
}

/// Save a validated configuration. A write without a new secret matches the previous issuer
/// and client ID in the write itself, so it cannot reuse a concurrently replaced secret.
pub async fn save(
    tx: &mut TenantTx,
    configuration: &OidcConfiguration,
    updated_by: UserId,
    now: Timestamp,
    keys: Option<&SecretKeys>,
) -> Result<StoredConfiguration, SaveError> {
    let organization_id = tx.organization_id();
    let ciphertext = configuration
        .client_secret
        .as_ref()
        .map(|secret| {
            let keys = keys.ok_or(SaveError::EncryptionNotConfigured)?;
            Ok::<_, SaveError>(keys.encrypt(
                secret.expose().as_bytes(),
                &client_secret_context(organization_id),
            )?)
        })
        .transpose()?;
    let sql = tenant_sql(if ciphertext.is_some() {
        SAVE_WITH_SECRET
    } else {
        SAVE_KEEPING_SECRET
    });
    let mut query = sqlx::query(&sql)
        .bind(organization_id.as_uuid())
        .bind(&configuration.issuer)
        .bind(&configuration.client_id)
        .bind(&configuration.allowed_email_domains)
        .bind(configuration.enabled)
        .bind(micros(now))
        .bind(updated_by.as_uuid());
    if let Some(ciphertext) = ciphertext {
        query = query.bind(ciphertext);
    }
    let row = query
        .fetch_optional(tx.conn())
        .await
        .map_err(DbError::from)?
        .ok_or(SaveError::SecretRequired)?;
    Ok(stored(&row)?)
}

/// Delete the transaction's configuration if it exists.
pub async fn delete(tx: &mut TenantTx) -> Result<bool, DbError> {
    Ok(sqlx::query(&tenant_sql(DELETE))
        .bind(tx.organization_id().as_uuid())
        .execute(tx.conn())
        .await?
        .rows_affected()
        > 0)
}
