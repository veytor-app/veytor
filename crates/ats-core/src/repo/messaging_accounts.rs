//! `messaging_channel_accounts` (spec §5.1), read and changed through the caller's own tenant
//! transaction. Secrets are stored and returned only as ciphertext: encryption and decryption
//! belong to [`crate::messaging::accounts`].
//!
//! `verification_revision` advances in the same statement as every change to the account's
//! verification material, routing identity, or status (ADR 0018 A1, A2). A change is written only
//! while the revision is the one the caller read ([`update`]).

use std::fmt;

use jiff::Timestamp;
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};

use crate::db::DbError;
use crate::ids::{ChannelAccountId, OrganizationId};
use crate::messaging::ChannelKind;
use crate::messaging::accounts::{AccountStatus, Templates};
use crate::repo::outreach::template_checks;
use crate::repo::{from_micros, micros, tenant_sql};
use crate::tenancy::{SystemTx, TenantTx};

/// An account as stored. `Debug` leaves the secrets and the staff text out.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredAccount {
    pub id: ChannelAccountId,
    pub organization_id: OrganizationId,
    pub kind: ChannelKind,
    pub display_name: String,
    pub sender_id: String,
    pub provider_account_id: String,
    /// Ciphertext.
    pub access_secret: Vec<u8>,
    /// Ciphertext; `None` for `sms`.
    pub webhook_secret: Option<Vec<u8>>,
    pub templates: Templates,
    pub status: AccountStatus,
    pub verification_revision: i64,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl fmt::Debug for StoredAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredAccount")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("status", &self.status)
            .field("verification_revision", &self.verification_revision)
            .finish_non_exhaustive()
    }
}

/// A new account, secrets already encrypted.
pub struct NewStoredAccount {
    pub id: ChannelAccountId,
    pub kind: ChannelKind,
    pub display_name: String,
    pub sender_id: String,
    pub provider_account_id: String,
    pub access_secret: Vec<u8>,
    pub webhook_secret: Option<Vec<u8>>,
    pub webhook_secret_digest: Option<[u8; 32]>,
    pub verify_token: Option<Vec<u8>>,
    pub templates: Templates,
}

/// A change to an account. `None` keeps the stored value. `bump_revision` is true when any field
/// of verification material or routing identity changes.
#[derive(Default)]
pub struct AccountChanges {
    pub display_name: Option<String>,
    pub sender_id: Option<String>,
    pub provider_account_id: Option<String>,
    pub access_secret: Option<Vec<u8>>,
    pub webhook_secret: Option<(Vec<u8>, [u8; 32])>,
    pub templates: Option<Templates>,
    pub bump_revision: bool,
}

/// Why a write did not happen, beyond a database failure.
#[derive(Debug, thiserror::Error)]
pub enum AccountWriteError {
    /// The organization already has an active account of this kind (`409 conflict`).
    #[error("the organization already has an active account of this kind")]
    ActiveExists,
    /// Another account (of any organization) already holds this provider account (`422`,
    /// pointer `/provider_account_id`); it names no owner.
    #[error("the provider account is already in use")]
    ProviderAccountTaken,
    /// Another account already holds this webhook secret (`422`, pointer `/webhook_secret`).
    #[error("the webhook secret is already in use")]
    WebhookSecretTaken,
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<sqlx::Error> for AccountWriteError {
    fn from(err: sqlx::Error) -> Self {
        if let sqlx::Error::Database(db) = &err
            && db.is_unique_violation()
        {
            match db.constraint() {
                Some("messaging_channel_accounts_active_kind_idx") => return Self::ActiveExists,
                Some("messaging_channel_accounts_provider_owner_idx") => {
                    return Self::ProviderAccountTaken;
                }
                Some("messaging_channel_accounts_webhook_secret_digest_idx") => {
                    return Self::WebhookSecretTaken;
                }
                _ => {}
            }
        }
        Self::Db(err.into())
    }
}

const LIST: &str = "\
SELECT id, organization_id, kind, display_name, sender_id, provider_account_id, access_secret,
    webhook_secret, templates::text AS templates, status, verification_revision,
    (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
    (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at
FROM messaging_channel_accounts
WHERE /*tenant*/organization_id = $1
ORDER BY created_at, id";

const GET: &str = "\
SELECT id, organization_id, kind, display_name, sender_id, provider_account_id, access_secret,
    webhook_secret, templates::text AS templates, status, verification_revision,
    (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
    (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at
FROM messaging_channel_accounts
WHERE /*tenant*/organization_id = $1 AND id = $2";

const GET_FOR_UPDATE: &str = "\
SELECT id, organization_id, kind, display_name, sender_id, provider_account_id, access_secret,
    webhook_secret, templates::text AS templates, status, verification_revision,
    (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
    (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at
FROM messaging_channel_accounts
WHERE /*tenant*/organization_id = $1 AND id = $2
FOR UPDATE";

const INSERT: &str = "\
INSERT INTO messaging_channel_accounts
    (id, organization_id, kind, adapter, display_name, sender_id, provider_account_id,
     access_secret, webhook_secret, webhook_secret_digest, verify_token, templates, status,
     verification_revision, created_at, updated_at)
VALUES ($2, $1, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12::text::jsonb, 'active', 1,
    to_timestamp($13::float8 / 1000000), to_timestamp($13::float8 / 1000000))";

const UPDATE: &str = "\
UPDATE messaging_channel_accounts SET
    display_name = COALESCE($3, display_name),
    sender_id = COALESCE($4, sender_id),
    provider_account_id = COALESCE($5, provider_account_id),
    access_secret = COALESCE($6, access_secret),
    webhook_secret = COALESCE($7, webhook_secret),
    webhook_secret_digest = COALESCE($8, webhook_secret_digest),
    templates = COALESCE($9::text::jsonb, templates),
    verification_revision = verification_revision + CASE WHEN $10 THEN 1 ELSE 0 END,
    updated_at = greatest(updated_at + interval '1 microsecond',
        to_timestamp($11::float8 / 1000000))
WHERE /*tenant*/organization_id = $1 AND id = $2
RETURNING id, organization_id, kind, display_name, sender_id, provider_account_id, access_secret,
    webhook_secret, templates::text AS templates, status, verification_revision,
    (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
    (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at";

const DISABLE: &str = "\
UPDATE messaging_channel_accounts SET
    status = 'disabled',
    verification_revision = verification_revision + 1,
    updated_at = greatest(updated_at + interval '1 microsecond',
        to_timestamp($3::float8 / 1000000))
WHERE /*tenant*/organization_id = $1 AND id = $2 AND status = 'active'
RETURNING id, organization_id, kind, display_name, sender_id, provider_account_id, access_secret,
    webhook_secret, templates::text AS templates, status, verification_revision,
    (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
    (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at";

/// Every query of this module, so a test can prove it ran each one (REL-01).
const HAS_OPEN_SESSION: &str = "SELECT EXISTS (SELECT 1 FROM messaging_sessions
WHERE /*tenant*/organization_id = $1 AND account_id = $2
    AND status IN ('initiated', 'awaiting_consent', 'in_question_loop'))";
pub const QUERIES: [&str; 6] = [LIST, GET, GET_FOR_UPDATE, UPDATE, DISABLE, HAS_OPEN_SESSION];

fn unknown(column: &'static str) -> DbError {
    #[derive(Debug, thiserror::Error)]
    #[error("{0} holds a value this build does not know")]
    struct UnknownValue(&'static str);
    DbError::Query(Box::new(UnknownValue(column)))
}

fn stored(row: &PgRow) -> Result<StoredAccount, DbError> {
    let kind: String = row.try_get("kind")?;
    let status: String = row.try_get("status")?;
    let templates: String = row.try_get("templates")?;
    Ok(StoredAccount {
        id: ChannelAccountId::from_uuid(row.try_get("id")?),
        organization_id: OrganizationId::from_uuid(row.try_get("organization_id")?),
        kind: ChannelKind::parse(&kind)
            .ok_or_else(|| unknown("messaging_channel_accounts.kind"))?,
        display_name: row.try_get("display_name")?,
        sender_id: row.try_get("sender_id")?,
        provider_account_id: row.try_get("provider_account_id")?,
        access_secret: row.try_get("access_secret")?,
        webhook_secret: row.try_get("webhook_secret")?,
        templates: serde_json::from_str(&templates)
            .map_err(|_| unknown("messaging_channel_accounts.templates"))?,
        status: AccountStatus::parse(&status)
            .ok_or_else(|| unknown("messaging_channel_accounts.status"))?,
        verification_revision: row.try_get("verification_revision")?,
        created_at: from_micros(row.try_get("created_at")?),
        updated_at: from_micros(row.try_get("updated_at")?),
    })
}

fn templates_json(templates: &Templates) -> Result<String, DbError> {
    serde_json::to_string(templates).map_err(|err| DbError::Query(Box::new(err)))
}

/// What authenticates a webhook, read by the account ID of its path before any tenant scope
/// exists (ADR 0018 A2). The secrets are still encrypted.
pub(crate) struct WebhookMaterial {
    pub organization_id: OrganizationId,
    pub sender_id: String,
    pub provider_account_id: String,
    pub webhook_secret: Option<Vec<u8>>,
    pub verify_token: Option<Vec<u8>>,
    pub verification_revision: i64,
}

/// The material of an `active` WhatsApp account; `None` for any other ID.
pub(crate) async fn webhook_material(
    pool: &PgPool,
    id: ChannelAccountId,
) -> Result<Option<WebhookMaterial>, DbError> {
    const MATERIAL: &str = "SELECT organization_id, sender_id, provider_account_id,
    webhook_secret, verify_token, verification_revision
FROM messaging_channel_accounts
WHERE id = $1 AND kind = 'whatsapp' AND status = 'active'";
    let mut tx = SystemTx::begin(pool).await?;
    let row = sqlx::query(MATERIAL)
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    tx.commit().await?;
    row.map(|row| {
        Ok(WebhookMaterial {
            organization_id: OrganizationId::from_uuid(row.try_get("organization_id")?),
            sender_id: row.try_get("sender_id")?,
            provider_account_id: row.try_get("provider_account_id")?,
            webhook_secret: row.try_get("webhook_secret")?,
            verify_token: row.try_get("verify_token")?,
            verification_revision: row.try_get("verification_revision")?,
        })
    })
    .transpose()
}

/// The organization's accounts, oldest first.
pub async fn list(tx: &mut TenantTx) -> Result<Vec<StoredAccount>, DbError> {
    let rows = sqlx::query(&tenant_sql(LIST))
        .bind(tx.organization_id().as_uuid())
        .fetch_all(tx.conn())
        .await?;
    rows.iter().map(stored).collect()
}

/// One account, or `None` (also for another organization's).
pub async fn get(
    tx: &mut TenantTx,
    id: ChannelAccountId,
) -> Result<Option<StoredAccount>, DbError> {
    let row = sqlx::query(&tenant_sql(GET))
        .bind(tx.organization_id().as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.as_ref().map(stored).transpose()
}

/// [`get`], locking the row until the transaction ends. Every change to an account locks it
/// first and touches no candidate data (ADR 0018 lock order).
pub async fn get_for_update(
    tx: &mut TenantTx,
    id: ChannelAccountId,
) -> Result<Option<StoredAccount>, DbError> {
    let row = sqlx::query(&tenant_sql(GET_FOR_UPDATE))
        .bind(tx.organization_id().as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.as_ref().map(stored).transpose()
}

/// The organization's lock of one channel (ADR 0017 B1), held until the transaction ends. An
/// account write takes it before it changes account state, and so does whatever must see the
/// active account and its checks unchanged. Take it after candidate and address locks and before
/// enrollment, message, and sequence locks.
pub async fn lock_channel(tx: &mut TenantTx, kind: ChannelKind) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended(
             'messaging.channel:' || $1::text || ':' || $2::text, 0))",
    )
    .bind(organization_id.as_uuid())
    .bind(kind.as_str())
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Whether an open screening session, in any unit, runs on the account. Under the account's
/// `FOR UPDATE` lock the answer holds until commit: a start's session insert waits for that lock.
pub async fn has_open_session(tx: &mut TenantTx, id: ChannelAccountId) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(&tenant_sql(HAS_OPEN_SESSION))
        .bind(tx.organization_id().as_uuid())
        .bind(id.as_uuid())
        .fetch_one(tx.conn())
        .await?)
}

/// Stores a new `active` account at revision 1.
pub async fn insert(
    tx: &mut TenantTx,
    account: &NewStoredAccount,
    now: Timestamp,
) -> Result<StoredAccount, AccountWriteError> {
    let adapter = account
        .kind
        .adapter()
        .ok_or_else(|| unknown("messaging_channel_accounts.kind"))?;
    let templates = templates_json(&account.templates)?;
    sqlx::query(INSERT)
        .bind(tx.organization_id().as_uuid())
        .bind(account.id.as_uuid())
        .bind(account.kind.as_str())
        .bind(adapter)
        .bind(&account.display_name)
        .bind(&account.sender_id)
        .bind(&account.provider_account_id)
        .bind(&account.access_secret)
        .bind(account.webhook_secret.as_deref())
        .bind(
            account
                .webhook_secret_digest
                .as_ref()
                .map(<[u8; 32]>::as_slice),
        )
        .bind(account.verify_token.as_deref())
        .bind(templates)
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    if account.kind == ChannelKind::Whatsapp {
        template_checks::enqueue(tx, account.id).await?;
    }
    get(tx, account.id)
        .await?
        .ok_or_else(|| unknown("messaging_channel_accounts.id").into())
}

/// Applies `changes` to an account whose row the transaction holds, and returns it. `None` when
/// no such account exists.
pub async fn update(
    tx: &mut TenantTx,
    id: ChannelAccountId,
    changes: &AccountChanges,
    now: Timestamp,
) -> Result<Option<StoredAccount>, AccountWriteError> {
    let templates = changes.templates.as_ref().map(templates_json).transpose()?;
    let row = sqlx::query(&tenant_sql(UPDATE))
        .bind(tx.organization_id().as_uuid())
        .bind(id.as_uuid())
        .bind(changes.display_name.as_deref())
        .bind(changes.sender_id.as_deref())
        .bind(changes.provider_account_id.as_deref())
        .bind(changes.access_secret.as_deref())
        .bind(
            changes
                .webhook_secret
                .as_ref()
                .map(|(cipher, _)| cipher.as_slice()),
        )
        .bind(
            changes
                .webhook_secret
                .as_ref()
                .map(|(_, digest)| digest.as_slice()),
        )
        .bind(templates)
        .bind(changes.bump_revision)
        .bind(micros(now))
        .fetch_optional(tx.conn())
        .await?;
    let account = row.as_ref().map(stored).transpose()?;
    // Any update advances `updated_at` and so makes the checks stale.
    if account
        .as_ref()
        .is_some_and(|a| a.kind == ChannelKind::Whatsapp && a.status == AccountStatus::Active)
    {
        template_checks::enqueue(tx, id).await?;
    }
    Ok(account)
}

/// Disables an `active` account and advances its revision. `None` when the account does not
/// exist or is already disabled.
pub async fn disable(
    tx: &mut TenantTx,
    id: ChannelAccountId,
    now: Timestamp,
) -> Result<Option<StoredAccount>, DbError> {
    let row = sqlx::query(&tenant_sql(DISABLE))
        .bind(tx.organization_id().as_uuid())
        .bind(id.as_uuid())
        .bind(micros(now))
        .fetch_optional(tx.conn())
        .await?;
    row.as_ref().map(stored).transpose()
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
