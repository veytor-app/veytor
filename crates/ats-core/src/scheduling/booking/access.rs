//! From a booking link's token to the one link it reaches (interview scheduling spec §7.5, ADR
//! 0023 A5).
//!
//! The MAC is checked before anything is read. One lookup by link ID then names the organization
//! and the unit, and everything after runs in that organization's transaction.

use sqlx::PgPool;
use uuid::Uuid;

use super::link::{LinkToken, SchedulingLinkKey};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, OrganizationId, SchedulingLinkId};
use crate::repo::{record_query, tenant_sql};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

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
