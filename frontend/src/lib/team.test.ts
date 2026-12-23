import { describe, expect, it } from "vitest";

import type { Me } from "./session";
import {
  accessChange,
  assignableOrgRoles,
  assignableUnitRoles,
  canManageRole,
  lockedMemberships,
  type MeBusinessUnit,
  membershipsFor,
  membershipUnits,
  sameMemberships,
  teamAbilities,
} from "./team";

function me(organization: string[], edition: Me["edition"] = "community"): Me {
  return {
    edition,
    enterprise_modules: [],
    user: { id: "u1", email: "ada@example.com", display_name: "Ada", org_role: "admin" },
    organization: { id: "o1", slug: "acme", name: "Acme" },
    business_units: [unit("b1"), unit("b2", { is_external_client: true }), unit("b3", { archived: true })],
    permissions: { organization, business_units: {} },
  };
}

function unit(id: string, overrides: Partial<MeBusinessUnit> = {}): MeBusinessUnit {
  return {
    id,
    name: `Unit ${id}`,
    country_code: "BR",
    currency_code: "BRL",
    distance_unit: "km",
    is_external_client: false,
    archived: false,
    role: null,
    ...overrides,
  };
}

const OWNER = ["users.read", "users.manage", "owners.manage"];
const ADMIN = ["users.read", "users.manage"];
const MEMBER = ["users.read"];

describe("team abilities (spec §6.1, §11 S7 AC 1)", () => {
  it("let owners give every role and manage owners", () => {
    const abilities = teamAbilities(me(OWNER));
    expect(assignableOrgRoles(abilities)).toEqual(["owner", "admin", "member"]);
    expect(canManageRole(abilities, "owner")).toBe(true);
  });

  it("hide every owner-only action from admins", () => {
    const abilities = teamAbilities(me(ADMIN));
    expect(assignableOrgRoles(abilities)).toEqual(["admin", "member"]);
    expect(canManageRole(abilities, "owner")).toBe(false);
    expect(canManageRole(abilities, "admin")).toBe(true);
    expect(canManageRole(abilities, "member")).toBe(true);
  });

  it("give a member who may only read the directory no action at all", () => {
    const abilities = teamAbilities(me(MEMBER));
    expect(abilities).toEqual({ manageUsers: false, manageOwners: false });
    expect(assignableOrgRoles(abilities)).toEqual([]);
    expect(canManageRole(abilities, "member")).toBe(false);
  });
});

describe("assignableUnitRoles (spec §9.1)", () => {
  it("never offers client reviewer in the Community build, even in an external-client unit", () => {
    for (const isExternal of [false, true]) {
      expect(assignableUnitRoles({ enterprise_modules: [] }, { is_external_client: isExternal })).toEqual([
        "recruiter",
        "hiring_manager",
        "interviewer",
      ]);
    }
    expect(assignableUnitRoles(undefined, { is_external_client: true })).not.toContain("client_reviewer");
  });

  it("offers client reviewer in the Enterprise build only in an external-client unit", () => {
    expect(assignableUnitRoles({ enterprise_modules: ["white_label_rpo"] }, { is_external_client: true })).toContain(
      "client_reviewer",
    );
    expect(
      assignableUnitRoles({ enterprise_modules: ["white_label_rpo"] }, { is_external_client: false }),
    ).not.toContain("client_reviewer");
  });
});

describe("memberships", () => {
  it("offer only units that are not archived", () => {
    expect(membershipUnits(me(OWNER)).map(({ id }) => id)).toEqual(["b1", "b2"]);
    expect(membershipUnits(undefined)).toEqual([]);
  });

  it("send none for owners and admins, and only units that can take one for members", () => {
    const units = membershipUnits(me(OWNER));
    const chosen = [
      { business_unit_id: "b1", role: "recruiter" as const },
      { business_unit_id: "b3", role: "interviewer" as const },
    ];
    expect(membershipsFor("admin", chosen, units)).toEqual([]);
    expect(membershipsFor("owner", chosen, units)).toEqual([]);
    expect(membershipsFor("member", chosen, units)).toEqual([{ business_unit_id: "b1", role: "recruiter" }]);
  });

  it("compare sets regardless of order", () => {
    const a = [
      { business_unit_id: "b1", role: "recruiter" as const },
      { business_unit_id: "b2", role: "interviewer" as const },
    ];
    expect(sameMemberships(a, a.toReversed())).toBe(true);
    expect(sameMemberships(a, [{ business_unit_id: "b1", role: "recruiter" }])).toBe(false);
    expect(sameMemberships(a, [a[0] as never, { business_unit_id: "b2", role: "hiring_manager" }])).toBe(false);
  });
});

describe("accessChange (spec §7.5)", () => {
  const units = membershipUnits(me(OWNER));
  // b3 is archived: the API keeps the membership, but the form cannot show or send it.
  const member = {
    org_role: "member" as const,
    memberships: [
      { business_unit_id: "b1", role: "recruiter" as const },
      { business_unit_id: "b3", role: "interviewer" as const },
    ],
  };
  const shown = membershipsFor("member", member.memberships, units);

  it("finds the memberships in archived units", () => {
    expect(lockedMemberships(member, units)).toEqual([{ business_unit_id: "b3", role: "interviewer" }]);
    expect(lockedMemberships({ memberships: shown }, units)).toEqual([]);
  });

  it("sends nothing when a member with an archived-unit membership is saved unchanged", () => {
    expect(accessChange(member, "member", shown, units)).toEqual({});
    // The form starts from the user's full set, archived unit included.
    expect(accessChange(member, "member", member.memberships, units)).toEqual({});
  });

  it("sends the shown set when the memberships change", () => {
    const next = [...shown, { business_unit_id: "b2", role: "hiring_manager" as const }];
    expect(accessChange(member, "member", next, units)).toEqual({ memberships: next });
  });

  it("sends the role, and memberships only for a member", () => {
    expect(accessChange(member, "admin", shown, units)).toEqual({ orgRole: "admin" });
    const admin = { org_role: "admin" as const, memberships: [] };
    expect(accessChange(admin, "member", shown, units)).toEqual({ orgRole: "member", memberships: shown });
    expect(accessChange(admin, "admin", [], units)).toEqual({});
  });
});
