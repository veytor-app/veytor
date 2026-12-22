//! `business_unit_memberships`, read and changed through the caller's own tenant transaction.

use std::collections::BTreeMap;

use jiff::Timestamp;
use sqlx::Row;

use crate::auth::permissions::BusinessUnitRole;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, UserId};
use crate::repo::{micros, tenant_sql};
use crate::tenancy::TenantTx;

/// Every user's memberships, by user and unit.
pub type MembershipsByUser = BTreeMap<UserId, BTreeMap<BusinessUnitId, BusinessUnitRole>>;

const FOR_USER: &str = "\
SELECT business_unit_id, role
FROM business_unit_memberships
WHERE /*tenant*/organization_id = $1 AND user_id = $2";

const COUNT_ROLE_IN_UNIT: &str = "\
SELECT count(*)
FROM business_unit_memberships
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND role = $3";

const ALL: &str = "\
SELECT user_id, business_unit_id, role
FROM business_unit_memberships
WHERE /*tenant*/organization_id = $1";

const DELETE_FOR_USER: &str = "\
DELETE FROM business_unit_memberships
WHERE /*tenant*/organization_id = $1 AND user_id = $2";

const INSERT_MANY: &str = "\
INSERT INTO business_unit_memberships
    (organization_id, user_id, business_unit_id, role, created_at)
SELECT $1, $2, unit, role, to_timestamp($5::float8 / 1000000)
FROM UNNEST($3::uuid[], $4::text[]) AS granted(unit, role)";

/// The queries that address one unit by its ID (see [`crate::repo::business_units::UNIT_QUERIES`]).
pub const UNIT_QUERIES: [&str; 1] = [COUNT_ROLE_IN_UNIT];

/// The memberships of one user of the transaction's organization, by unit. Empty for a user of
/// another organization.
pub async fn for_user(
    tx: &mut TenantTx,
    user_id: UserId,
) -> Result<BTreeMap<BusinessUnitId, BusinessUnitRole>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(FOR_USER))
        .bind(organization_id.as_uuid())
        .bind(user_id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter()
        .map(|row| {
            let role: String = row.try_get("role")?;
            Ok((
                BusinessUnitId::from_uuid(row.try_get("business_unit_id")?),
                BusinessUnitRole::parse(&role)
                    .ok_or_else(|| DbError::Query(Box::new(UnknownRole)))?,
            ))
        })
        .collect()
}

/// How many memberships with `role` one unit of the transaction's organization has.
pub async fn count_role_in_unit(
    tx: &mut TenantTx,
    business_unit_id: BusinessUnitId,
    role: BusinessUnitRole,
) -> Result<i64, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(COUNT_ROLE_IN_UNIT))
        .bind(organization_id.as_uuid())
        .bind(business_unit_id.as_uuid())
        .bind(role.as_str())
        .fetch_one(tx.conn())
        .await?)
}

/// Every membership of the transaction's organization, by user.
pub async fn all(tx: &mut TenantTx) -> Result<MembershipsByUser, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(ALL))
        .bind(organization_id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    let mut by_user = MembershipsByUser::new();
    for row in rows {
        let role: String = row.try_get("role")?;
        by_user
            .entry(UserId::from_uuid(row.try_get("user_id")?))
            .or_default()
            .insert(
                BusinessUnitId::from_uuid(row.try_get("business_unit_id")?),
                BusinessUnitRole::parse(&role)
                    .ok_or_else(|| DbError::Query(Box::new(UnknownRole)))?,
            );
    }
    Ok(by_user)
}

/// Deletes every membership of one user of the transaction's organization. Returns how many
/// there were.
pub async fn delete_for_user(tx: &mut TenantTx, user_id: UserId) -> Result<u64, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query(&tenant_sql(DELETE_FOR_USER))
        .bind(organization_id.as_uuid())
        .bind(user_id.as_uuid())
        .execute(tx.conn())
        .await?
        .rows_affected())
}

/// Replaces one user's memberships with `memberships`. The units are already known to belong
/// to the transaction's organization; the composite foreign keys reject any other.
pub async fn replace_for_user(
    tx: &mut TenantTx,
    user_id: UserId,
    memberships: &BTreeMap<BusinessUnitId, BusinessUnitRole>,
    now: Timestamp,
) -> Result<(), DbError> {
    delete_for_user(tx, user_id).await?;
    if memberships.is_empty() {
        return Ok(());
    }
    let organization_id = tx.organization_id();
    let units: Vec<uuid::Uuid> = memberships.keys().map(|unit| unit.as_uuid()).collect();
    let roles: Vec<&str> = memberships.values().map(|role| role.as_str()).collect();
    // One statement for the whole list (spec §7.5, bounded work under the locks).
    sqlx::query(INSERT_MANY)
        .bind(organization_id.as_uuid())
        .bind(user_id.as_uuid())
        .bind(&units)
        .bind(&roles)
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
#[error("business_unit_memberships.role holds a value this build does not know")]
struct UnknownRole;
