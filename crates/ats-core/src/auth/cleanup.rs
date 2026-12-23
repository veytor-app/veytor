//! System cleanup: expired sessions, password reset tokens, throttling windows (ADR 0003 §1,
//! §3), expired or used privacy portal links and expired portal sessions (ADR 0004 §6), and
//! expired or used SSO sign-in flows (ATS-001 §9.2.6).

use jiff::Timestamp;
use sqlx::PgPool;

use crate::auth::password_reset::{self, ResetThrottle};
use crate::auth::sessions;
use crate::auth::throttle::LoginThrottle;
use crate::db::DbError;
use crate::repo::micros;
use crate::tenancy::SystemTx;

/// What one [`purge_expired`] call deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PurgeReport {
    pub sessions: u64,
    pub throttle_windows: u64,
    pub reset_tokens: u64,
    pub reset_windows: u64,
    pub portal_links: u64,
    pub portal_sessions: u64,
    pub sso_flows: u64,
    pub submissions: u64,
    pub identity: crate::identity::cleanup::PurgeReport,
}

/// System scope: deletes every session that expired, every password reset token that expired
/// or was used, every login or reset throttling window that ended before `now` (the portal link
/// counters share the reset windows), every portal link that expired or was used, and every
/// portal session that expired, every SSO sign-in flow that expired or was used, and the
/// phone-proof rows that aged out ([`crate::identity::cleanup::purge_expired`]), and every
/// expired unconfirmed application ([`crate::fast_apply::purge::expired`]).
pub async fn purge_expired(pool: &PgPool, now: Timestamp) -> Result<PurgeReport, DbError> {
    Ok(PurgeReport {
        sessions: sessions::purge_expired(pool, now).await?,
        throttle_windows: LoginThrottle::new(pool.clone()).purge_expired(now).await?,
        reset_tokens: password_reset::purge_expired_tokens(pool, now).await?,
        reset_windows: ResetThrottle::new(pool.clone()).purge_expired(now).await?,
        portal_links: crate::portal::links::purge_expired(pool, now).await?,
        portal_sessions: crate::portal::sessions::purge_expired(pool, now).await?,
        sso_flows: purge_sso_flows(pool, now).await?,
        submissions: crate::fast_apply::purge::expired(pool, now).await?,
        identity: crate::identity::cleanup::purge_expired(pool, now).await?,
    })
}

async fn purge_sso_flows(pool: &PgPool, now: Timestamp) -> Result<u64, DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    let deleted = sqlx::query(
        "DELETE FROM sso_sign_in_flows AS flow
         USING (
             SELECT id, organization_id FROM sso_sign_in_flows
             WHERE expires_at <= to_timestamp($1::float8 / 1000000) OR used_at IS NOT NULL
             FOR UPDATE SKIP LOCKED
         ) AS expired
         WHERE flow.id = expired.id AND flow.organization_id = expired.organization_id",
    )
    .bind(micros(now))
    .execute(tx.conn())
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(deleted)
}
