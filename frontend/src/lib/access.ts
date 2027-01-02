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
  | "imports.manage"
  | "assessments.read"
  | "assessments.manage"
  | "scheduling.read"
  | "scheduling.manage"
  | "jobs.manage"
  | "applications.read"
  | "applications.manage"
  | "jobs.approve"
  | "candidates.read"
  | "candidates.manage"
  | "candidates.pii.read"
  | "interviews.read"
  | "interviews.manage"
  | "interviews.feedback.write"
  | "screening.read"
  | "offers.read"
  | "offers.manage"
  | "offers.approve"
  | "analytics.read"
  | "spam.review";

/**
 * What a page needs: an organization permission, any one of several, or a permission in the active
 * business unit. `orAnyUnit` also opens a page that spans units to a holder of that permission in
 * any unit. `anyUnit` with `orOrg` is a page that never follows the active unit.
 */
export type PageAccess =
  | { org: OrgPermission }
  | { anyOrg: readonly OrgPermission[] }
  | { unit: UnitPermission; orAnyUnit?: UnitPermission }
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
  if ("org" in access) {
    return hasOrgPermission(me, access.org);
  }
  const inAnyUnit = (permission: UnitPermission) =>
    Object.keys(me?.permissions.business_units ?? {}).some((id) => hasUnitPermission(me, id, permission));
  if ("anyUnit" in access) {
    return hasOrgPermission(me, access.orOrg) || inAnyUnit(access.anyUnit);
  }
  const { unit, orAnyUnit } = access;
  return hasUnitPermission(me, activeBusinessUnitId, unit) || (orAnyUnit !== undefined && inAnyUnit(orAnyUnit));
}

/**
 * The session of the app shell. The `_app` route guard has already loaded it, so this reads the
 * cached answer without asking the API again.
 */
export function useMe(): Me | undefined {
  const { data } = useQuery({ ...sessionQueryOptions(), refetchOnMount: false });
  return data ?? undefined;
}
