/**
 * What the signed-in user may open (multi-tenant workspaces spec §6.2, §11 S5 AC 5). The answer
 * comes from `Me`: organization-wide permissions in `permissions.organization`, and business unit
 * permissions per unit ID in `permissions.business_units`. The API enforces every permission; the
 * app only hides what the user cannot use and shows the `403` page on a direct visit.
 */
import { useQuery } from "@tanstack/react-query";

import { type Me, type Session, sessionQueryOptions } from "./session";

/** Organization-wide permissions (spec §6.2) the app checks. */
export type OrgPermission =
  | "organization.read"
  | "organization.manage"
  | "owners.manage"
  | "users.read"
  | "users.manage"
  | "business_units.manage"
  | "roles.read"
  | "api_keys.manage"
  | "llm_credentials.manage"
  | "sso.manage"
  | "license.read"
  | "privacy.read"
  | "privacy.manage"
  | "messaging.manage"
  | "mcp_keys.manage_own"
  | "webhooks.manage";

/** Permissions checked in one business unit (spec §6.2). */
export type UnitPermission =
  | "business_unit.read"
  | "jobs.read"
  | "career_site.manage"
  | "referrals.create"
  | "jobs.manage"
  | "applications.read"
  | "applications.manage"
  | "jobs.approve"
  | "candidates.read"
  | "candidates.manage"
  | "candidates.pii.read"
  | "interviews.feedback.write"
  | "screening.read"
  | "analytics.read";

/**
 * What a page needs: an organization permission, any one of several, a permission in the active
  * business unit, or, for a page that covers several units, a permission in any of them or an
  * organization permission.
  */
export type PageAccess =
  | { org: OrgPermission }
  | { anyOrg: readonly OrgPermission[] }
  | { unit: UnitPermission }
  | { anyUnit: UnitPermission; orOrg: OrgPermission };

export function hasOrgPermission(me: Session | undefined, permission: OrgPermission): boolean {
  return me?.permissions.organization.includes(permission) ?? false;
}

export function hasUnitPermission(
  me: Session | undefined,
  businessUnitId: string | null | undefined,
  permission: UnitPermission,
): boolean {
  if (!me || !businessUnitId) {
    return false;
  }
  return me.permissions.business_units[businessUnitId]?.includes(permission) ?? false;
}

/** Whether `me` may open a page that needs `access`; `undefined` means every signed-in user may. */
export function canAccess(
  me: Session | undefined,
  activeBusinessUnitId: string | null | undefined,
  access: PageAccess | undefined,
): boolean {
  if (!access) {
    return me != null;
  }
  if ("anyOrg" in access) {
    return access.anyOrg.some((permission) => hasOrgPermission(me, permission));
  }
  if ("anyUnit" in access) {
    const units = Object.keys(me?.permissions.business_units ?? {});
    return hasOrgPermission(me, access.orOrg) || units.some((unit) => hasUnitPermission(me, unit, access.anyUnit));
  }
  return "org" in access ? hasOrgPermission(me, access.org) : hasUnitPermission(me, activeBusinessUnitId, access.unit);
}

/**
 * The session of the app shell. The `_app` route guard has already loaded it, so this reads the
 * cached answer without asking the API again.
 */
export function useMe(): Me | undefined {
  const { data } = useQuery({ ...sessionQueryOptions(), refetchOnMount: false });
  return data ?? undefined;
}
