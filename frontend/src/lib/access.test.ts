import { describe, expect, it } from "vitest";

import { canAccess, hasOrgPermission, hasUnitPermission } from "./access";
import type { Me } from "./session";

const UNIT_A = "6f1f1c3e-0000-4000-8000-00000000000a";
const UNIT_B = "6f1f1c3e-0000-4000-8000-00000000000b";

/** A member who is a recruiter in unit A and an interviewer in unit B. */
const MEMBER: Me = {
  edition: "community",
  enterprise_modules: [],
  organization: { id: "6f1f1c3e-0000-4000-8000-000000000001", name: "Acme", slug: "acme" },
  user: {
    id: "6f1f1c3e-0000-4000-8000-000000000002",
    display_name: "Grace Hopper",
    email: "grace@acme.example.com",
    org_role: "member",
  },
  business_units: [],
  permissions: {
    organization: ["organization.read", "users.read", "roles.read"],
    business_units: {
      [UNIT_A]: ["business_unit.read", "jobs.read", "candidates.read"],
      [UNIT_B]: ["business_unit.read", "jobs.read", "interviews.feedback.write"],
    },
  },
};

describe("permissions from Me", () => {
  it("answers organization permissions", () => {
    expect(hasOrgPermission(MEMBER, "roles.read")).toBe(true);
    expect(hasOrgPermission(MEMBER, "business_units.manage")).toBe(false);
    expect(hasOrgPermission(null, "organization.read")).toBe(false);
    expect(hasOrgPermission(undefined, "organization.read")).toBe(false);
  });

  it("answers unit permissions in the given unit only", () => {
    expect(hasUnitPermission(MEMBER, UNIT_A, "candidates.read")).toBe(true);
    expect(hasUnitPermission(MEMBER, UNIT_B, "candidates.read")).toBe(false);
    expect(hasUnitPermission(MEMBER, "6f1f1c3e-0000-4000-8000-0000000000ff", "jobs.read")).toBe(false);
    expect(hasUnitPermission(MEMBER, null, "jobs.read")).toBe(false);
  });

  it("lets every signed-in user open a page without a permission, and nobody signed out", () => {
    expect(canAccess(MEMBER, null, undefined)).toBe(true);
    expect(canAccess(null, null, undefined)).toBe(false);
  });

  it("checks a page's organization permission, or its unit permission in the active unit", () => {
    expect(canAccess(MEMBER, UNIT_A, { org: "business_units.manage" })).toBe(false);
    expect(canAccess(MEMBER, UNIT_A, { org: "roles.read" })).toBe(true);
    expect(canAccess(MEMBER, UNIT_A, { unit: "candidates.read" })).toBe(true);
    expect(canAccess(MEMBER, UNIT_B, { unit: "candidates.read" })).toBe(false);
    expect(canAccess(MEMBER, null, { unit: "jobs.read" })).toBe(false);
  });

  it("opens a page that spans units to a holder of its permission in any unit", () => {
    const access = { unit: "offers.read", orAnyUnit: "candidates.read" } as const;
    expect(canAccess(MEMBER, UNIT_B, access)).toBe(true);
    expect(canAccess(MEMBER, UNIT_B, { unit: "offers.read", orAnyUnit: "offers.approve" })).toBe(false);
  });
});
