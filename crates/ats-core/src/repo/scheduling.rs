//! Scheduling preferences and interviewer pools, read and written through a tenant transaction.

use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;
use sqlx::types::Json;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{BusinessUnitId, InterviewerPoolId, UserId};
use crate::repo::{from_micros, micros, tenant_sql};
use crate::scheduling::pools::{Allocation, Interviewer, PoolRecord, interviewer_roles};
use crate::scheduling::preferences::{Preferences, ValidPreferences, WeeklyHours};
use crate::tenancy::TenantTx;

const GET_PREFERENCES: &str = "\
SELECT time_zone, weekly_hours, buffer_minutes, daily_cap, revision,
       (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at
FROM scheduling_preferences
WHERE /*tenant*/organization_id = $1 AND user_id = $2";

const UPSERT_PREFERENCES: &str = "\
INSERT INTO scheduling_preferences AS p (
    organization_id, user_id, time_zone, weekly_hours, buffer_minutes, daily_cap, revision,
    updated_at
) VALUES ($1, $2, $3, $4, $5, $6, 1, to_timestamp($7::float8 / 1000000))
ON CONFLICT (organization_id, user_id) DO UPDATE
SET time_zone = EXCLUDED.time_zone, weekly_hours = EXCLUDED.weekly_hours,
    buffer_minutes = EXCLUDED.buffer_minutes, daily_cap = EXCLUDED.daily_cap,
    revision = p.revision + 1, updated_at = EXCLUDED.updated_at
WHERE /*tenant*/p.organization_id = $1
RETURNING revision";

const INTERVIEWERS: &str = "\
SELECT u.id, u.display_name,
       u.status = 'active' AND (
           u.org_role = ANY($4) OR EXISTS (
               SELECT 1 FROM business_unit_memberships m
               WHERE m.organization_id = u.organization_id AND m.user_id = u.id
                 AND m.business_unit_id = $3 AND m.role = ANY($5)
           )
       ) AS has_access,
       (SELECT c.status FROM calendar_connections c
        WHERE c.organization_id = u.organization_id AND c.user_id = u.id) AS connection_status,
       EXISTS (SELECT 1 FROM scheduling_preferences p
               WHERE p.organization_id = u.organization_id AND p.user_id = u.id)
           AS has_preferences
FROM users u
WHERE /*tenant*/u.organization_id = $1 AND u.id = ANY($2)";

macro_rules! select_pool {
    ($rest:literal) => {
        concat!(
            "SELECT id, name, allocation, round_robin_cursor, created_by,
       (extract(epoch FROM archived_at) * 1000000)::bigint AS archived_at,
       (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
       (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at
FROM interviewer_pools
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 ",
            $rest
        )
    };
}

const LIST_POOLS: &str = select_pool!("AND ($3 OR archived_at IS NULL) ORDER BY name, id");
const GET_POOL: &str = select_pool!("AND id = $3");
const LOCK_POOL: &str = select_pool!("AND id = $3 FOR UPDATE");

const INSERT_POOL: &str = "\
INSERT INTO interviewer_pools (
    id, organization_id, business_unit_id, name, allocation, created_by, created_at, updated_at
)
SELECT $3, $1, $2, $4, $5, $6, to_timestamp($7::float8 / 1000000),
       to_timestamp($7::float8 / 1000000)
ON CONFLICT (organization_id, business_unit_id, name) WHERE archived_at IS NULL DO NOTHING";

const UPDATE_POOL: &str = "\
UPDATE interviewer_pools
SET name = $4, allocation = $5, round_robin_cursor = $6,
    updated_at = to_timestamp($7::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

const ARCHIVE_POOL: &str = "\
UPDATE interviewer_pools
SET archived_at = to_timestamp($4::float8 / 1000000),
    updated_at = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

const POOL_MEMBERS: &str = "\
SELECT pool_id, user_id FROM interviewer_pool_members
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND pool_id = ANY($3)
ORDER BY pool_id, position";

const DELETE_MEMBERS: &str = "\
DELETE FROM interviewer_pool_members
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND pool_id = $3";

const INSERT_MEMBERS: &str = "\
INSERT INTO interviewer_pool_members (
    organization_id, business_unit_id, pool_id, user_id, position
)
SELECT $1, $2, $3, member.user_id, (member.position - 1)::smallint
FROM unnest($4::uuid[]) WITH ORDINALITY AS member (user_id, position)";

pub async fn get_preferences(
    tx: &mut TenantTx,
    user_id: UserId,
) -> Result<Option<Preferences>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(GET_PREFERENCES))
        .bind(organization_id.as_uuid())
        .bind(user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.map(|row| {
        let hours: Json<WeeklyHours> = row.try_get("weekly_hours")?;
        Ok(Preferences {
            values: ValidPreferences {
                time_zone: row.try_get("time_zone")?,
                weekly_hours: hours.0,
                buffer_minutes: row.try_get("buffer_minutes")?,
                daily_cap: row.try_get("daily_cap")?,
            },
            revision: row.try_get("revision")?,
            updated_at: from_micros(row.try_get("updated_at")?),
        })
    })
    .transpose()
}

/// The caller holds the user's interviewer lock.
pub(crate) async fn upsert_preferences(
    tx: &mut TenantTx,
    user_id: UserId,
    values: ValidPreferences,
    now: Timestamp,
) -> Result<Preferences, DbError> {
    let organization_id = tx.organization_id();
    let revision = sqlx::query_scalar(&tenant_sql(UPSERT_PREFERENCES))
        .bind(organization_id.as_uuid())
        .bind(user_id.as_uuid())
        .bind(&values.time_zone)
        .bind(Json(&values.weekly_hours))
        .bind(values.buffer_minutes)
        .bind(values.daily_cap)
        .bind(micros(now))
        .fetch_one(tx.conn())
        .await?;
    Ok(Preferences {
        values,
        revision,
        updated_at: now,
    })
}

/// What decides the eligibility of the named users in the unit. A user of another organization
/// is not in the answer.
pub async fn interviewers(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    users: &[UserId],
) -> Result<Vec<Interviewer>, DbError> {
    let organization_id = tx.organization_id();
    let ids: Vec<Uuid> = users.iter().map(|user| user.as_uuid()).collect();
    let (organization_roles, unit_roles) = interviewer_roles();
    let rows = sqlx::query(&tenant_sql(INTERVIEWERS))
        .bind(organization_id.as_uuid())
        .bind(ids)
        .bind(unit.as_uuid())
        .bind(organization_roles)
        .bind(unit_roles)
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter()
        .map(|row| {
            Ok(Interviewer {
                user_id: UserId::from_uuid(row.try_get("id")?),
                display_name: row.try_get("display_name")?,
                has_access: row.try_get("has_access")?,
                connection_status: row.try_get("connection_status")?,
                has_preferences: row.try_get("has_preferences")?,
            })
        })
        .collect()
}

fn pool(row: PgRow) -> Result<PoolRecord, DbError> {
    let allocation: String = row.try_get("allocation")?;
    let cursor: Option<Uuid> = row.try_get("round_robin_cursor")?;
    let archived: Option<i64> = row.try_get("archived_at")?;
    Ok(PoolRecord {
        id: InterviewerPoolId::from_uuid(row.try_get("id")?),
        name: row.try_get("name")?,
        allocation: Allocation::parse(&allocation)
            .ok_or_else(|| DbError::from(sqlx::Error::Decode("unknown pool allocation".into())))?,
        round_robin_cursor: cursor.map(UserId::from_uuid),
        archived_at: archived.map(from_micros),
        created_by: row.try_get("created_by")?,
        created_at: from_micros(row.try_get("created_at")?),
        updated_at: from_micros(row.try_get("updated_at")?),
    })
}

pub async fn list_pools(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    include_archived: bool,
) -> Result<Vec<PoolRecord>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(LIST_POOLS))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(include_archived)
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter().map(pool).collect()
}

async fn one_pool(
    tx: &mut TenantTx,
    query: &'static str,
    unit: BusinessUnitId,
    id: InterviewerPoolId,
) -> Result<Option<PoolRecord>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(query))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.map(pool).transpose()
}

pub async fn get_pool(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: InterviewerPoolId,
) -> Result<Option<PoolRecord>, DbError> {
    one_pool(tx, GET_POOL, unit, id).await
}

pub(crate) async fn lock_pool(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: InterviewerPoolId,
) -> Result<Option<PoolRecord>, DbError> {
    one_pool(tx, LOCK_POOL, unit, id).await
}

/// `false` when the name is taken.
pub(crate) async fn insert_pool(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    pool: &PoolRecord,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    crate::repo::record_query(INSERT_POOL);
    let result = sqlx::query(INSERT_POOL)
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(pool.id.as_uuid())
        .bind(&pool.name)
        .bind(pool.allocation.as_str())
        .bind(&pool.created_by)
        .bind(micros(pool.created_at))
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected() == 1)
}

/// `false` when the new name is taken; the transaction is then of no further use.
pub(crate) async fn update_pool(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    pool: &PoolRecord,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let result = sqlx::query(&tenant_sql(UPDATE_POOL))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(pool.id.as_uuid())
        .bind(&pool.name)
        .bind(pool.allocation.as_str())
        .bind(pool.round_robin_cursor.map(UserId::as_uuid))
        .bind(micros(pool.updated_at))
        .execute(tx.conn())
        .await;
    match result {
        Ok(_) => Ok(true),
        Err(sqlx::Error::Database(error))
            if error.constraint() == Some("interviewer_pools_name_idx") =>
        {
            Ok(false)
        }
        Err(error) => Err(error.into()),
    }
}

pub(crate) async fn archive_pool(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: InterviewerPoolId,
    now: Timestamp,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(ARCHIVE_POOL))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// The members of the named pools, each pool's in rotation order.
pub async fn pool_members(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    pools: &[InterviewerPoolId],
) -> Result<Vec<(InterviewerPoolId, UserId)>, DbError> {
    let organization_id = tx.organization_id();
    let ids: Vec<Uuid> = pools.iter().map(|pool| pool.as_uuid()).collect();
    let rows = sqlx::query(&tenant_sql(POOL_MEMBERS))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(ids)
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter()
        .map(|row| {
            Ok((
                InterviewerPoolId::from_uuid(row.try_get("pool_id")?),
                UserId::from_uuid(row.try_get("user_id")?),
            ))
        })
        .collect()
}

pub(crate) async fn replace_members(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    pool: InterviewerPoolId,
    members: &[UserId],
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(DELETE_MEMBERS))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(pool.as_uuid())
        .execute(tx.conn())
        .await?;
    let ids: Vec<Uuid> = members.iter().map(|user| user.as_uuid()).collect();
    crate::repo::record_query(INSERT_MEMBERS);
    sqlx::query(INSERT_MEMBERS)
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(pool.as_uuid())
        .bind(ids)
        .execute(tx.conn())
        .await?;
    Ok(())
}
