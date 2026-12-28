//! From a booking link's token to the one link it reaches (interview scheduling spec §7.5, ADR
//! 0023 A5).
//!
//! The MAC is checked before anything is read. One lookup by link ID then names the organization
//! and the unit, and everything after runs in that organization's transaction.

use std::net::IpAddr;
use std::time::Duration;

use jiff::Timestamp;
use sha2::{Digest as _, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use super::link::{LinkToken, SchedulingLinkKey};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, OrganizationId, SchedulingLinkId};
use crate::repo::{record_query, tenant_sql};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// Requests per IP address and minute, and per link and hour (spec §7.5).
const IP_LIMIT: i32 = 120;
const LINK_LIMIT: i32 = 300;
/// Slot reads per link and minute: each one reads the providers.
const SLOT_LIMIT: i32 = 30;

const OWNER_OF_LINK: &str =
    "SELECT organization_id, business_unit_id FROM scheduling_links WHERE id = $1";

/// Whether the link still works, by the database clock of the transaction: an `open` link until
/// it expires, a `booked` one until 24 hours after its interview ends.
const CURRENT: &str = "\
SELECT EXISTS (
    SELECT 1 FROM scheduling_links l
    JOIN candidates c ON c.organization_id = l.organization_id
        AND c.business_unit_id = l.business_unit_id AND c.id = l.candidate_id
    WHERE /*tenant*/l.organization_id = $1 AND l.business_unit_id = $2 AND l.id = $3
      AND l.link_version = $4 AND c.anonymized_at IS NULL
      AND ((l.status = 'open' AND now() < l.expires_at)
           OR (l.status = 'booked' AND EXISTS (
                   SELECT 1 FROM scheduled_events e
                   WHERE e.organization_id = l.organization_id AND e.link_id = l.id
                     AND e.status = 'confirmed'
                     AND now() <= e.ends_at + INTERVAL '24 hours'))))";

/// One verified booking link, for one request. It is not an `AuthContext` and cannot become one,
/// and only [`verify`] builds it:
///
/// ```compile_fail
/// let forged = ats_core::scheduling::booking::access::SchedulingContext {
///     organization: ats_core::ids::OrganizationId::new(),
///     unit: ats_core::ids::BusinessUnitId::new(),
///     link: ats_core::ids::SchedulingLinkId::new(),
///     link_version: 1,
/// };
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchedulingContext {
    organization: OrganizationId,
    unit: BusinessUnitId,
    link: SchedulingLinkId,
    link_version: i32,
}

impl SchedulingContext {
    pub fn organization(&self) -> OrganizationId {
        self.organization
    }

    pub fn unit(&self) -> BusinessUnitId {
        self.unit
    }

    pub fn link(&self) -> SchedulingLinkId {
        self.link
    }

    pub fn link_version(&self) -> i32 {
        self.link_version
    }
}

/// The context of `token`, or `None` for every token that does not work, whatever the reason:
/// the caller answers them all alike.
pub async fn verify(
    pool: &PgPool,
    key: &SchedulingLinkKey,
    token: &str,
) -> Result<Option<SchedulingContext>, DbError> {
    let Some(named) = LinkToken::verify(key, token) else {
        return Ok(None);
    };
    let mut system = SystemTx::begin(pool).await?;
    record_query(OWNER_OF_LINK);
    let owner: Option<(Uuid, Uuid)> = sqlx::query_as(OWNER_OF_LINK)
        .bind(named.link_id.as_uuid())
        .fetch_optional(system.conn())
        .await?;
    system.commit().await?;
    let Some((organization, unit)) = owner else {
        return Ok(None);
    };
    let context = SchedulingContext {
        organization: OrganizationId::from_uuid(organization),
        unit: BusinessUnitId::from_uuid(unit),
        link: named.link_id,
        link_version: named.link_version,
    };
    let mut tx = TenantTx::begin(pool, &TenantScope::new(context.organization)).await?;
    let current: bool = sqlx::query_scalar(&tenant_sql(CURRENT))
        .bind(context.organization.as_uuid())
        .bind(context.unit.as_uuid())
        .bind(context.link.as_uuid())
        .bind(context.link_version)
        .fetch_one(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(current.then_some(context))
}

fn counter_key(scope: &[u8], value: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"veytor.scheduling-rate.");
    hasher.update(scope);
    hasher.update(b".v1\0");
    hasher.update(value);
    hasher.finalize().into()
}

/// Counts one request from `ip`, or says how long its window lasts still.
pub async fn take_ip(
    pool: &PgPool,
    ip: IpAddr,
    now: Timestamp,
) -> Result<Result<(), Duration>, DbError> {
    let value = crate::auth::throttle::ip_key(ip);
    let key = counter_key(b"ip", &value);
    crate::offers::access::take(pool, key, IP_LIMIT, Duration::from_secs(60), now).await
}

/// Counts one request for the link a token with a valid MAC names. Each version has its own
/// window: the holder of an ended link must not use up the current one's.
pub async fn take_link(
    pool: &PgPool,
    named: LinkToken,
    now: Timestamp,
) -> Result<Result<(), Duration>, DbError> {
    let mut value = named.link_id.as_uuid().as_bytes().to_vec();
    value.extend_from_slice(&named.link_version.to_be_bytes());
    let key = counter_key(b"link", &value);
    crate::offers::access::take(pool, key, LINK_LIMIT, Duration::from_secs(3600), now).await
}

/// Counts one slot read of the link, in a window of its own.
pub async fn take_slots(
    pool: &PgPool,
    named: LinkToken,
    now: Timestamp,
) -> Result<Result<(), Duration>, DbError> {
    let mut value = named.link_id.as_uuid().as_bytes().to_vec();
    value.extend_from_slice(&named.link_version.to_be_bytes());
    let key = counter_key(b"slots", &value);
    crate::offers::access::take(pool, key, SLOT_LIMIT, Duration::from_secs(60), now).await
}
