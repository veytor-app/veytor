import { afterEach, describe, expect, it, vi } from "vitest";

import {
  activeBusinessUnitKey,
  type MeBusinessUnit,
  resolveActiveBusinessUnit,
  selectableBusinessUnits,
  storeActiveBusinessUnit,
} from "./active-business-unit";
import type { Me } from "./session";

function unit(id: string, overrides: Partial<MeBusinessUnit> = {}): MeBusinessUnit {
  return {
    id,
    name: `Unit ${id}`,
    country_code: "BR",
    currency_code: "BRL",
    distance_unit: "km",
    is_external_client: false,
    archived: false,
    ...overrides,
  };
}

function meWith(units: MeBusinessUnit[]): Me {
  return {
    edition: "community",
    enterprise_modules: [],
    organization: { id: "org", name: "Acme", slug: "acme" },
    user: { id: "user-1", display_name: "Ada", email: "ada@acme.example.com", org_role: "owner" },
    business_units: units,
    permissions: { organization: [], business_units: {} },
  };
}

describe("the active business unit", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("offers the units that are not archived, in API order", () => {
    const units = [unit("b"), unit("a", { archived: true }), unit("c")];
    expect(selectableBusinessUnits(meWith(units)).map(({ id }) => id)).toEqual(["b", "c"]);
    expect(selectableBusinessUnits(undefined)).toEqual([]);
  });

  it("is the stored unit while it is selectable, else the first unit, else none", () => {
    const units = [unit("a"), unit("b")];
    expect(resolveActiveBusinessUnit(units, "b")?.id).toBe("b");
    expect(resolveActiveBusinessUnit(units, "archived-or-gone")?.id).toBe("a");
    expect(resolveActiveBusinessUnit(units, null)?.id).toBe("a");
    expect(resolveActiveBusinessUnit([], "a")).toBeNull();
  });

  it("is stored per user", () => {
    expect(activeBusinessUnitKey("user-1")).toBe("talvoro.activeBusinessUnit.user-1");
    expect(activeBusinessUnitKey("user-2")).not.toBe(activeBusinessUnitKey("user-1"));
    const storage = new Map<string, string>();
    vi.stubGlobal("localStorage", {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => storage.set(key, value),
    });
    storeActiveBusinessUnit("user-1", "b");
    expect(storage.get("talvoro.activeBusinessUnit.user-1")).toBe("b");
    expect(storage.has("talvoro.activeBusinessUnit.user-2")).toBe(false);
  });
});
