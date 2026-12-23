import { describe, expect, it } from "vitest";

import enUS from "@/locales/en-US.json";
import ptBR from "@/locales/pt-BR.json";

import { readFileSync } from "node:fs";

// The API's role matrix snapshot: a backend test keeps it equal to every permission the API has.
const snapshot = readFileSync(
  new URL("../../../crates/ats-core/src/auth/permissions/role_matrix.snapshot", import.meta.url),
  "utf8",
);
const permissionIds = snapshot
  .split("\n")
  .filter((line) => line !== "" && !line.startsWith("#"))
  .map((line) => line.split("|")[0]?.trim() ?? "");

function labelOf(locale: typeof enUS | typeof ptBR, id: string): unknown {
  return id
    .split(".")
    .reduce<unknown>(
      (node, part) => (node as Record<string, unknown> | undefined)?.[part],
      locale.settings.roles.permissions,
    );
}

describe("permission labels on the Roles page", () => {
  it("reads the permissions from the role matrix snapshot", () => {
    expect(permissionIds).toContain("organization.read");
    expect(permissionIds).toContain("scorecards.read_all");
  });

  it.each([
    ["en-US", enUS],
    ["pt-BR", ptBR],
  ] as const)("has a %s label for every permission", (_name, locale) => {
    const unlabelled = permissionIds.filter((id) => typeof labelOf(locale, id) !== "string");
    expect(unlabelled).toEqual([]);
  });
});
