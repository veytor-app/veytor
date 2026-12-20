import { describe, expect, it } from "vitest";

import { type ShellPageSlug, settingsPage, shellPage } from "./route-shell-page";

const SLUGS: readonly ShellPageSlug[] = ["jobs", "candidates", "pipeline", "inbox", "documents"];

describe("shellPage", () => {
  it("finds the nav item of every route shell", () => {
    for (const slug of SLUGS) {
      const page = shellPage(slug);
      expect(page.item.testId).toBe(`nav-${slug}`);
      expect(page.meta.titleKey).toBe(page.item.labelKey);
    }
  });

  it("puts route shells under the Workspace group", () => {
    for (const slug of SLUGS) {
      expect(shellPage(slug).meta.groupKey).toBe("nav.groups.workspace");
    }
  });
});

describe("settingsPage", () => {
  it("finds the Team, Business units, and Roles pages under Settings", () => {
    expect(settingsPage("nav-settings-team")).toMatchObject({
      item: { to: "/settings/team", access: { org: "users.read" } },
      meta: { titleKey: "nav.settingsTeam", groupKey: "nav.settings" },
    });
    expect(settingsPage("nav-settings-business-units")).toMatchObject({
      item: { to: "/settings/business-units", access: { org: "business_units.manage" } },
      meta: { titleKey: "nav.settingsBusinessUnits", groupKey: "nav.settings" },
    });
    expect(settingsPage("nav-settings-roles").item.access).toEqual({ org: "roles.read" });
  });

  it("fails for an unknown item", () => {
    expect(() => settingsPage("nav-settings-unknown")).toThrow("No settings nav item");
  });
});
