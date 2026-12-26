/**
 * The team: users, their roles and business unit memberships, and pending invitations
 * (multi-tenant workspaces spec §7.5, §11 S7), through the generated client. React Query keeps the
 * answers; every write refreshes what it changed.
 *
 * The API enforces every rule. These helpers only decide what the page offers, so that an admin is
 * never shown an action only an owner may take, and `client_reviewer` is offered only where the API
 * could accept it (spec §9.1).
 */
import { type QueryClient, queryOptions } from "@tanstack/react-query";

import { hasOrgPermission } from "./access";
import { type ApiClient, apiClient } from "./api-client";
import type { components } from "./api-types.gen";
import { hasEnterpriseModule } from "./license";
import type { Locale } from "./preferences";
import { type Me, SESSION_QUERY_KEY } from "./session";

export type TeamUser = components["schemas"]["UserBody"];
export type Invitation = components["schemas"]["InvitationBody"];
export type Membership = components["schemas"]["MembershipBody"];
export type OrgRole = components["schemas"]["OrgRoleName"];
export type UnitRole = components["schemas"]["BusinessUnitRoleName"];
export type CreateInvitation = components["schemas"]["CreateInvitation"];
export type MeBusinessUnit = Me["business_units"][number];

export const ORG_ROLES: readonly OrgRole[] = ["owner", "admin", "member"];
export const UNIT_ROLES: readonly UnitRole[] = ["recruiter", "hiring_manager", "interviewer", "client_reviewer"];

/** An Enterprise feature asked of the Community build, such as assigning `client_reviewer` (spec §4). */
export const ENTERPRISE_FEATURE_TYPE = "urn:talvoro:problem:enterprise-feature";

/** The `expected_access_version` sent with a save is out of date: the user's access changed since it was read. */
export const USER_ACCESS_CHANGED_TYPE = "urn:talvoro:problem:user-access-changed";

export const USERS_QUERY_KEY = ["users"] as const;
export const INVITATIONS_QUERY_KEY = ["invitations"] as const;

/** `GET /v1/users`: every user of the organization, active and deactivated, by name. Needs `users.read`. */
export function usersQueryOptions(client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: USERS_QUERY_KEY,
    queryFn: async ({ signal }) => (await client.GET("/v1/users", { signal })).users,
  });
}

/** `GET /v1/invitations`: pending invitations, newest first, expired ones marked. Needs `users.manage`. */
export function invitationsQueryOptions(client: ApiClient = apiClient) {
  return queryOptions({
    queryKey: INVITATIONS_QUERY_KEY,
    queryFn: async ({ signal }) => (await client.GET("/v1/invitations", { signal })).invitations,
  });
}

/** What the signed-in user may do on the Team page. */
export type TeamAbilities = {
  /** Invite, resend, revoke, change roles and memberships, deactivate and reactivate. */
  manageUsers: boolean;
  /** The same for owners, and making someone an owner. */
  manageOwners: boolean;
};

export function teamAbilities(me: Me | undefined): TeamAbilities {
  return {
    manageUsers: hasOrgPermission(me, "users.manage"),
    manageOwners: hasOrgPermission(me, "owners.manage"),
  };
}

/** The organization roles the user may give: `owner` only with `owners.manage` (spec §6.1). */
export function assignableOrgRoles(abilities: TeamAbilities): OrgRole[] {
  if (!abilities.manageUsers) {
    return [];
  }
  return ORG_ROLES.filter((role) => role !== "owner" || abilities.manageOwners);
}

/** Whether the signed-in user may change someone with `role`: an owner only with `owners.manage`. */
export function canManageRole(abilities: TeamAbilities, role: OrgRole): boolean {
  return abilities.manageUsers && (role !== "owner" || abilities.manageOwners);
}

/**
 * The business unit roles that may be offered in `unit` (spec §5.4, §9.1): `client_reviewer` only
 * with the `white_label_rpo` license module and only in an external-client unit.
 */
export function assignableUnitRoles(
  me: Pick<Me, "enterprise_modules"> | undefined,
  unit: Pick<MeBusinessUnit, "is_external_client">,
) {
  return UNIT_ROLES.filter(
    (role) => role !== "client_reviewer" || (hasEnterpriseModule(me, "white_label_rpo") && unit.is_external_client),
  );
}

/** A `client_reviewer` membership without `white_label_rpo` grants nothing (license spec §6.5). */
export function isInertMembership(
  me: Pick<Me, "enterprise_modules"> | undefined,
  membership: Pick<Membership, "role">,
): boolean {
  return membership.role === "client_reviewer" && !hasEnterpriseModule(me, "white_label_rpo");
}

/** The units memberships may be given in: every unit the user can read that is not archived. */
export function membershipUnits(me: Me | undefined): MeBusinessUnit[] {
  return me?.business_units.filter((unit) => !unit.archived) ?? [];
}

/**
 * The memberships to send for `role`: owners and admins act in every unit and have none (spec
 * §5.4), and only units that can still take a membership are kept.
 */
export function membershipsFor(role: OrgRole, memberships: readonly Membership[], units: readonly MeBusinessUnit[]) {
  if (role !== "member") {
    return [];
  }
  return memberships.filter((membership) => units.some((unit) => unit.id === membership.business_unit_id));
}

/**
 * The memberships `user` holds in units that can no longer take one: archiving a unit keeps its
 * memberships, but `PUT /v1/users/{id}/memberships` refuses them (`memberships.archived_unit`), so
 * any membership change removes them.
 */
export function lockedMemberships(user: Pick<TeamUser, "memberships">, units: readonly MeBusinessUnit[]) {
  return user.memberships.filter((membership) => !units.some((unit) => unit.id === membership.business_unit_id));
}

/**
 * What the Edit access form sends for `role` and the `memberships` picked in `units`; an
 * `undefined` field is left as it is. A member's set is sent when it changed, and after a demotion
 * to member. It is compared with the user's memberships in the same `units`, so memberships the form
 * cannot show (archived units) never count as a change by themselves.
 */
export function accessChange(
  user: Pick<TeamUser, "org_role" | "memberships">,
  role: OrgRole,
  memberships: readonly Membership[],
  units: readonly MeBusinessUnit[],
): UserAccessChange {
  const next = membershipsFor(role, memberships, units);
  const change: UserAccessChange = {};
  if (role !== user.org_role) {
    change.orgRole = role;
  }
  if (
    role === "member" &&
    (change.orgRole !== undefined || !sameMemberships(next, membershipsFor(role, user.memberships, units)))
  ) {
    change.memberships = next;
  }
  return change;
}

/** Whether two membership sets give the same role in the same units, in any order. */
export function sameMemberships(a: readonly Membership[], b: readonly Membership[]): boolean {
  const key = (list: readonly Membership[]) =>
    list
      .map(({ business_unit_id, role }) => `${business_unit_id}:${role}`)
      .toSorted()
      .join(",");
  return key(a) === key(b);
}

async function refresh(queryClient: QueryClient, keys: readonly (readonly string[])[]): Promise<void> {
  await Promise.all(keys.map((queryKey) => queryClient.invalidateQueries({ queryKey })));
}

/** `POST /v1/invitations`: sends the email with a link that works for 7 days. */
export async function invite(queryClient: QueryClient, body: CreateInvitation, client: ApiClient = apiClient) {
  const invitation = await client.POST("/v1/invitations", { body });
  await refresh(queryClient, [INVITATIONS_QUERY_KEY]);
  return invitation;
}

/** `POST /v1/invitations/{id}/resend`: a new link; the previous one stops working. */
export async function resendInvitation(
  queryClient: QueryClient,
  invitationId: string,
  locale: Locale,
  client: ApiClient = apiClient,
) {
  const invitation = await client.POST("/v1/invitations/{invitation_id}/resend", {
    params: { path: { invitation_id: invitationId } },
    body: { locale },
  });
  await refresh(queryClient, [INVITATIONS_QUERY_KEY]);
  return invitation;
}

/** `DELETE /v1/invitations/{id}`: the link stops working at once. */
export async function revokeInvitation(queryClient: QueryClient, invitationId: string, client: ApiClient = apiClient) {
  await client.DELETE("/v1/invitations/{invitation_id}", { params: { path: { invitation_id: invitationId } } });
  await refresh(queryClient, [INVITATIONS_QUERY_KEY]);
}

export type UserAccessChange = {
  /** The new organization role, or `undefined` to keep it. */
  orgRole?: OrgRole;
  /** The complete new membership set, or `undefined` to keep it. Only for `member` users. */
  memberships?: Membership[];
};

/**
 * Changes a user's organization role, then their memberships (`PATCH /v1/users/{id}`, then
 * `PUT /v1/users/{id}/memberships`). Promoting a member removes their memberships on the server, so
 * memberships are only sent for a user who is a member after the role change. The session is
 * refreshed too: the signed-in user may have changed their own access.
 *
 * `accessVersion` is the version of the record the change was made from, so the server refuses it
 * when someone else changed the access since. After a role change, the memberships carry the version
 * of that answer, which `onRoleStored` also hands to the caller.
 */
export async function changeUserAccess(
  queryClient: QueryClient,
  userId: string,
  change: UserAccessChange,
  { accessVersion, onRoleStored }: { accessVersion?: string | null; onRoleStored?: (user: TeamUser) => void } = {},
  client: ApiClient = apiClient,
): Promise<void> {
  let version = accessVersion ?? undefined;
  try {
    if (change.orgRole !== undefined) {
      const stored = await client.PATCH("/v1/users/{user_id}", {
        params: { path: { user_id: userId } },
        body: { org_role: change.orgRole, expected_access_version: version },
      });
      version = stored.access_version ?? undefined;
      onRoleStored?.(stored);
    }
    if (change.memberships !== undefined) {
      await client.PUT("/v1/users/{user_id}/memberships", {
        params: { path: { user_id: userId }, query: { expected_access_version: version } },
        body: change.memberships,
      });
    }
  } finally {
    // A role change that went through before a membership refusal is shown as it now is.
    await refresh(queryClient, [USERS_QUERY_KEY, SESSION_QUERY_KEY]);
  }
}

/** `POST /v1/users/{id}/deactivate` or `/reactivate`. Deactivation ends the user's sessions. */
export async function setUserActive(
  queryClient: QueryClient,
  userId: string,
  active: boolean,
  client: ApiClient = apiClient,
) {
  const init = { params: { path: { user_id: userId } } };
  const user = active
    ? await client.POST("/v1/users/{user_id}/reactivate", init)
    : await client.POST("/v1/users/{user_id}/deactivate", init);
  await refresh(queryClient, [USERS_QUERY_KEY]);
  return user;
}
