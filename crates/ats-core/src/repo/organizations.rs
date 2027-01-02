//! `organizations`, read through the caller's own tenant transaction.

use jiff::Timestamp;
use sqlx::Row;

use crate::db::DbError;
use crate::ids::OrganizationId;
use crate::repo::{from_micros, tenant_sql};
use crate::tenancy::TenantTx;

/// The caller's organization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Organization {
    pub id: OrganizationId,
    pub slug: String,
    pub name: String,
    pub outreach_daily_cap: i16,
    pub created_at: Timestamp,
}

const GET: &str = "\
SELECT id, slug, name, outreach_daily_cap, (extract(epoch FROM created_at) * 1000000)::bigint AS created_at
FROM organizations
WHERE /*tenant*/id = $1
ORDER BY id";

/// The transaction's organization.
pub async fn current(tx: &mut TenantTx) -> Result<Option<Organization>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(GET))
        .bind(organization_id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.map(|row| {
        Ok(Organization {
            id: OrganizationId::from_uuid(row.try_get("id")?),
            slug: row.try_get("slug")?,
            name: row.try_get("name")?,
            outreach_daily_cap: row.try_get("outreach_daily_cap")?,
            created_at: from_micros(row.try_get("created_at")?),
        })
    })
    .transpose()
    .map_err(|err: sqlx::Error| err.into())
}

const RENAME: &str = "\
UPDATE organizations SET name = $2
WHERE /*tenant*/id = $1";

const SET_CAP: &str = "\
UPDATE organizations SET outreach_daily_cap = $2
WHERE /*tenant*/id = $1";

const SET_BOTH: &str = "\
UPDATE organizations SET name = $2, outreach_daily_cap = $3
WHERE /*tenant*/id = $1";

const LOCK: &str = "\
SELECT id FROM organizations
WHERE /*tenant*/id = $1
FOR NO KEY UPDATE";

const KEY_SHARE: &str = "\
SELECT id FROM organizations
WHERE /*tenant*/id = $1
FOR KEY SHARE";

/// Updates only the supplied settings in one statement. The caller validates both values.
pub async fn update_settings(
    tx: &mut TenantTx,
    name: Option<&str>,
    outreach_daily_cap: Option<i16>,
) -> Result<bool, DbError> {
    let id = tx.organization_id().as_uuid();
    let sql = tenant_sql(match (name, outreach_daily_cap) {
        (Some(_), Some(_)) => SET_BOTH,
        (Some(_), None) => RENAME,
        (None, Some(_)) => SET_CAP,
        (None, None) => return Ok(false),
    });
    let mut query = sqlx::query(&sql).bind(id);
    if let Some(name) = name {
        query = query.bind(name);
    }
    if let Some(cap) = outreach_daily_cap {
        query = query.bind(cap);
    }
    Ok(query.execute(tx.conn()).await?.rows_affected() == 1)
}

/// Locks the transaction's organization row until the transaction ends, so that checks of an
/// organization-wide invariant (at least one active business unit, no `client_reviewer` in a
/// unit that stops being an external client) cannot race with each other.
///
/// The lock is `FOR NO KEY UPDATE` (ADR 0007 §1): it conflicts with every other holder of this
/// lock, but not with the `FOR KEY SHARE` that an insert referencing the organization takes, so a
/// sign-in or a password reset request never waits for a team or key write. Foreign-key checks
/// can also take key-share locks while an organization writer waits on a candidate.
pub async fn lock(tx: &mut TenantTx) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(LOCK))
        .bind(organization_id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    Ok(())
}

/// Locks the transaction's organization row `FOR KEY SHARE` until the transaction ends, and
/// returns whether the organization exists.
///
/// This is the lock that inserting a row which references the organization takes anyway. A
/// transaction that will lock one of the organization's rows and then insert such a row takes
/// it first, so it waits for a [`lock`] holder (which goes on to update those rows) instead of
/// holding a row that holder needs: the organization row comes before its users' rows.
pub async fn key_share(tx: &mut TenantTx) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(KEY_SHARE))
        .bind(organization_id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    Ok(row.is_some())
}

/// The organization's daily code send ceiling; `None` when it uses the default
/// (consent spec §7.13).
pub async fn code_send_ceiling(tx: &mut TenantTx) -> Result<Option<i32>, DbError> {
    let organization_id = tx.organization_id();
    let ceiling = sqlx::query_scalar(&tenant_sql(
        "SELECT daily_code_send_ceiling FROM organizations WHERE /*tenant*/id = $1",
    ))
    .bind(organization_id.as_uuid())
    .fetch_one(tx.conn())
    .await?;
    Ok(ceiling)
}

/// Sets the organization's daily code send ceiling and returns the previous value (`None` when it
/// was the default). The caller validates the range and holds the organization lock.
pub async fn set_code_send_ceiling(
    tx: &mut TenantTx,
    ceiling: i32,
) -> Result<Option<i32>, DbError> {
    let previous = code_send_ceiling(tx).await?;
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(
        "UPDATE organizations SET daily_code_send_ceiling = $2 WHERE /*tenant*/id = $1",
    ))
    .bind(organization_id.as_uuid())
    .bind(ceiling)
    .execute(tx.conn())
    .await?;
    Ok(previous)
}
