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
use crate::safe_cause::purge_failed;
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
    pub calendar_requests: u64,
    pub submissions: u64,
    pub identity: crate::identity::cleanup::PurgeReport,
}

/// At least one purge of [`purge_expired`] failed. The others ran.
#[derive(Debug, thiserror::Error)]
#[error("an expiry purge failed")]
pub struct PurgeFailed {
    /// [`crate::fast_apply::purge::expired`] failed.
    pub applications: bool,
    /// Any other purge failed.
    pub others: bool,
    /// The first failure.
    #[source]
    pub source: DbError,
}

/// System scope: deletes every session that expired, every password reset token that expired
/// or was used, every login or reset throttling window that ended before `now` (the portal link
/// counters share the reset windows), every portal link that expired or was used, and every
/// portal session that expired, every SSO sign-in flow that expired or was used, and the
/// phone-proof rows that aged out ([`crate::identity::cleanup::purge_expired`]), and every
/// expired unconfirmed application ([`crate::fast_apply::purge::expired`]).
///
/// Every purge runs, also when an earlier one failed, and each failure is logged.
pub async fn purge_expired(pool: &PgPool, now: Timestamp) -> Result<PurgeReport, PurgeFailed> {
    let sessions = logged("sessions", sessions::purge_expired(pool, now).await);
    let throttle_windows = logged(
        "login_throttle_windows",
        LoginThrottle::new(pool.clone()).purge_expired(now).await,
    );
    let reset_tokens = logged(
        "password_reset_tokens",
        password_reset::purge_expired_tokens(pool, now).await,
    );
    let reset_windows = logged(
        "password_reset_windows",
        ResetThrottle::new(pool.clone()).purge_expired(now).await,
    );
    let portal_links = logged(
        "portal_links",
        crate::portal::links::purge_expired(pool, now).await,
    );
    let portal_sessions = logged(
        "portal_sessions",
        crate::portal::sessions::purge_expired(pool, now).await,
    );
    let sso_flows = logged("sso_sign_in_flows", purge_sso_flows(pool, now).await);
    let calendar_requests = logged(
        "calendar_oauth_requests",
        purge_calendar_requests(pool, now).await,
    );
    let submissions = crate::fast_apply::purge::expired(pool, now).await;
    let identity = logged(
        "identity_rows",
        crate::identity::cleanup::purge_expired(pool, now).await,
    );

    let applications_failed = submissions.is_err();
    let others_failed = [
        &sessions,
        &throttle_windows,
        &reset_tokens,
        &reset_windows,
        &portal_links,
        &portal_sessions,
        &sso_flows,
        &calendar_requests,
    ]
    .iter()
    .any(|purge| purge.is_err())
        || identity.is_err();
    let report = || -> Result<PurgeReport, DbError> {
        Ok(PurgeReport {
            sessions: sessions?,
            throttle_windows: throttle_windows?,
            reset_tokens: reset_tokens?,
            reset_windows: reset_windows?,
            portal_links: portal_links?,
            portal_sessions: portal_sessions?,
            sso_flows: sso_flows?,
            calendar_requests: calendar_requests?,
            submissions: submissions?,
            identity: identity?,
        })
    };
    report().map_err(|source| PurgeFailed {
        applications: applications_failed,
        others: others_failed,
        source,
    })
}

/// Logs the failure of one purge. The submission purge logs its own, with the organization.
fn logged<T>(purge: &'static str, result: Result<T, DbError>) -> Result<T, DbError> {
    result.inspect_err(|error| purge_failed(purge, None, None, error))
}

async fn purge_calendar_requests(pool: &PgPool, now: Timestamp) -> Result<u64, DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    let deleted = sqlx::query(
        "DELETE FROM calendar_oauth_requests
         WHERE expires_at <= to_timestamp($1::float8 / 1000000)",
    )
    .bind(micros(now))
    .execute(tx.conn())
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(deleted)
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
