//! `identity_send_quota`: the day's lane counters and the staff raise, read and written by staff
//! (consent spec §7.13). The delivery claim reserves against the same row.

use sqlx::Row;

use crate::db::DbError;
use crate::repo::tenant_sql;
use crate::tenancy::TenantTx;

/// One UTC day's counters and the staff raise.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DayQuota {
    pub public_sent: i64,
    pub confirm_sent: i64,
    pub notice_sent: i64,
    pub recovery_sent: i64,
    /// The staff raise of today's ceiling: it adds to the recovery allowance only.
    pub recovery_raise: i64,
}

/// The row of `day`, or `None` when the day has no row yet (nothing was reserved or raised).
pub async fn day(tx: &mut TenantTx, day: &str) -> Result<Option<DayQuota>, DbError> {
    let row = sqlx::query(&tenant_sql(
        "SELECT public_sent, confirm_sent, notice_sent, recovery_sent, recovery_raise
         FROM identity_send_quota
         WHERE /*tenant*/organization_id = $1 AND day = $2::date",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(day)
    .fetch_optional(tx.conn())
    .await?;
    Ok(row.map(|row| DayQuota {
        public_sent: i64::from(row.get::<i32, _>("public_sent")),
        confirm_sent: i64::from(row.get::<i32, _>("confirm_sent")),
        notice_sent: i64::from(row.get::<i32, _>("notice_sent")),
        recovery_sent: i64::from(row.get::<i32, _>("recovery_sent")),
        recovery_raise: i64::from(row.get::<i32, _>("recovery_raise")),
    }))
}

/// Sets the staff raise of `day`. A caller that reports the previous value reads the row under a
/// lock first (`day`, after `repo::organizations::lock`).
pub async fn raise_today(tx: &mut TenantTx, day: &str, raise: i64) -> Result<(), DbError> {
    sqlx::query(&tenant_sql(
        "INSERT INTO identity_send_quota (organization_id, day, recovery_raise)
         VALUES ($1, $2::date, $3)
         ON CONFLICT (organization_id, day) DO UPDATE SET recovery_raise = EXCLUDED.recovery_raise
         WHERE /*tenant*/identity_send_quota.organization_id = $1",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(day)
    .bind(i32::try_from(raise).unwrap_or(i32::MAX))
    .execute(tx.conn())
    .await?;
    Ok(())
}
