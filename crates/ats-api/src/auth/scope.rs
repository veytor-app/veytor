//! The [`BusinessUnitScope`] extractor (spec §7.2, ADR 0003 §1).

use ats_core::auth::permissions::{
    ApiKeyGrant, AuthError, OrgPermission, Permissions, UnitPermission,
};
use ats_core::ids::BusinessUnitId;
use ats_core::repo;
use ats_core::repo::business_units::BusinessUnit;
use axum::extract::{FromRequestParts, RawPathParams};
use axum::http::request::Parts;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{AuthContext, DeferredSession, Principal};
use crate::error::ApiError;

/// The path parameter that names the unit in every route under `/v1/business-units/…`.
pub const PATH_PARAMETER: &str = "business_unit_id";

/// The business unit named by a `/v1/business-units/{business_unit_id}/…` path, resolved in the
/// caller's organization, and the caller.
///
/// - A unit of another organization, an unknown ID, or a malformed ID is `404 not-found`.
/// - An archived unit is `404 not-found` too, unless the caller holds `business_units.manage`.
/// - A unit where the caller's only membership is inert under the license is `404 not-found`.
/// - A unit the caller may not read (`business_unit.read`) is `403 forbidden`.
///
/// Handlers pass `business_unit.id` with their transaction to repository functions, which
/// filter on both the organization and the unit.
#[derive(Debug, Clone)]
pub struct BusinessUnitScope {
    pub ctx: AuthContext,
    pub business_unit: BusinessUnit,
}

impl FromRequestParts<AppState> for BusinessUnitScope {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let ctx = AuthContext::from_request_parts(parts, state).await?;
        let id = unit_from_path(parts, state).await?;
        Self::for_unit(ctx, id).await
    }
}

/// For staff-only content, reject an API key before even resolving the unit.
pub struct StaffBusinessUnitScope(pub BusinessUnitScope);

impl FromRequestParts<AppState> for StaffBusinessUnitScope {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let ctx = AuthContext::from_request_parts(parts, state).await?;
        ctx.staff_principal().ok_or(ApiError::Forbidden)?;
        let id = unit_from_path(parts, state).await?;
        Ok(Self(BusinessUnitScope::for_unit(ctx, id).await?))
    }
}

/// A unit-scoped request whose credential activity is deferred until the write verdict.
pub struct DeferredBusinessUnitScope {
    pub deferred: DeferredSession,
    pub business_unit: BusinessUnit,
}

impl FromRequestParts<AppState> for DeferredBusinessUnitScope {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let deferred = DeferredSession::from_request_parts(parts, state).await?;
        let id = unit_from_path(parts, state).await?;
        let scope = BusinessUnitScope::for_unit(deferred.0.clone(), id).await?;
        Ok(Self {
            deferred,
            business_unit: scope.business_unit,
        })
    }
}

async fn unit_from_path(parts: &mut Parts, state: &AppState) -> Result<BusinessUnitId, ApiError> {
    let params = RawPathParams::from_request_parts(parts, state)
        .await
        .map_err(|_| ApiError::NotFound)?;
    params
        .iter()
        .find(|(name, _)| *name == PATH_PARAMETER)
        .and_then(|(_, value)| Uuid::parse_str(value).ok())
        .map(BusinessUnitId::from_uuid)
        .ok_or(ApiError::NotFound)
}

impl BusinessUnitScope {
    /// The scope of unit `id` for `ctx`, decided as the extractor decides it: also for a tool,
    /// which takes the unit as an argument, and for deferred authentication.
    pub(crate) async fn for_unit(ctx: AuthContext, id: BusinessUnitId) -> Result<Self, ApiError> {
        let mut tx = ctx.tenant_tx().await?;
        let unit = repo::business_units::get(&mut tx, id).await?;
        tx.commit().await?;
        // A business unit key's unit comes before every permission check (§7.2, item
        // 15): another unit of its organization, active or archived, is `404 not-found`
        // exactly like a unit of another organization. A user's answers are unchanged.
        if let Principal::ApiKey {
            grant: ApiKeyGrant::BusinessUnit {
                business_unit_id, ..
            },
            ..
        } = ctx.principal
            && business_unit_id != id
        {
            return Err(ApiError::NotFound);
        }
        let business_unit = resolve(ctx.permissions(), unit)?;
        Ok(Self { ctx, business_unit })
    }
}

/// The decision of [`BusinessUnitScope`] for a unit looked up in the caller's organization
/// (`None` when it is not there).
pub fn resolve(
    permissions: &Permissions,
    unit: Option<BusinessUnit>,
) -> Result<BusinessUnit, AuthError> {
    let unit = unit
        .filter(|row| !permissions.is_inert_in(row.id))
        .ok_or(AuthError::NotFound)?;
    if unit.is_archived() && !permissions.has(OrgPermission::BusinessUnitsManage) {
        return Err(AuthError::NotFound);
    }
    permissions.require_in(unit.id, UnitPermission::BusinessUnitRead)?;
    Ok(unit)
}

/// Live subscriptions hide unreadable units and stop on archival even for owners.
pub fn live_unit(
    permissions: &Permissions,
    unit: Option<BusinessUnit>,
) -> Result<BusinessUnit, AuthError> {
    let unit = resolve(permissions, unit.filter(|row| !row.is_archived()))
        .map_err(|_| AuthError::NotFound)?;
    permissions.require_in(unit.id, UnitPermission::ApplicationsRead)?;
    Ok(unit)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use ats_core::auth::OrgRole;
    use ats_core::auth::permissions::BusinessUnitRole;
    use ats_core::business_units::BrandingConfig;
    use ats_core::country_packs::DistanceUnit;

    use super::*;

    fn unit(archived: bool) -> BusinessUnit {
        BusinessUnit {
            id: BusinessUnitId::new(),
            name: "Acme Brasil".to_owned(),
            country_code: "BR".to_owned(),
            tax_id: None,
            currency_code: "BRL".to_owned(),
            distance_unit: DistanceUnit::Km,
            is_external_client: false,
            branding_config: BrandingConfig::default(),
            privacy_contact_email: None,
            retention_days: None,
            industry_vertical: None,
            company_summary: None,
            website_url: None,
            archived_at: archived.then(|| "2026-12-01T00:00:00Z".parse().unwrap()),
            created_at: "2026-11-30T00:00:00Z".parse().unwrap(),
        }
    }

    #[test]
    fn a_unit_outside_the_organization_is_not_found_for_everyone() {
        for role in OrgRole::ALL {
            let permissions = Permissions::for_user(role, &BTreeMap::new());
            assert_eq!(resolve(&permissions, None), Err(AuthError::NotFound));
        }
    }

    #[test]
    fn owners_and_admins_resolve_every_unit_archived_or_not() {
        for role in [OrgRole::Owner, OrgRole::Admin] {
            let permissions = Permissions::for_user(role, &BTreeMap::new());
            for archived in [false, true] {
                let unit = unit(archived);
                assert_eq!(resolve(&permissions, Some(unit.clone())), Ok(unit));
            }
        }
    }

    /// Every business unit role reads its own unit, and nothing else; an archived unit is hidden
    /// from members even with a membership.
    #[test]
    fn members_resolve_only_their_own_active_units() {
        let own = unit(false);
        let other = unit(false);
        let archived = unit(true);
        for role in BusinessUnitRole::ALL {
            let permissions = Permissions::for_user(
                OrgRole::Member,
                &BTreeMap::from([(own.id, role), (archived.id, role)]),
            );
            assert_eq!(resolve(&permissions, Some(own.clone())), Ok(own.clone()));
            assert_eq!(
                resolve(&permissions, Some(other.clone())),
                Err(AuthError::Forbidden)
            );
            assert_eq!(
                resolve(&permissions, Some(archived.clone())),
                Err(AuthError::NotFound)
            );
        }
        let without = Permissions::for_user(OrgRole::Member, &BTreeMap::new());
        assert_eq!(resolve(&without, Some(own)), Err(AuthError::Forbidden));
    }
}
