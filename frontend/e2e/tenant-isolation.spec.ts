/**
 * Isolation as the user sees it (multi-tenant workspaces spec §4 "Existence is private", §11 S7
 * AC 5), with real users and the real API: no permission is stubbed.
 *
 * - **403 isolation** (roles and business units within one organization): a recruiter of one unit
 *   opening another unit of the same organization gets the `403` page, and the API answers `403`;
 *   business unit settings show the `403` page too.
 * - **404 isolation** (another organization): the owner of a second organization, created by
 *   `bootstrap` (`support/global-setup.ts`), opening a unit ID of the first gets the not-found
 *   page, and the API answers `404`, exactly as for a unit that does not exist.
 *
 * Runs in every project: `en-US` and `pt-BR`, Light and Dark.
 */
import type { Page } from "@playwright/test";

import { otherAccountFor } from "./support/accounts";
import { type AppDriver, expect, test } from "./support/app-test";
import { overviewRequests } from "./support/overview";
import { OwnerApi, signInAs } from "./support/team-api";
import { randomUUID } from "node:crypto";

function apiUrl(app: AppDriver, path: string): string {
  return new URL(path, app.monitor.apiBase).toString();
}

async function screenshot(page: Page, name: string, outputPath: (name: string) => string): Promise<void> {
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await page.screenshot({ path: outputPath(name), fullPage: true });
}

/** Opens `path` and returns the status of the API's answer to `GET url`. */
async function openAndAnswer(page: Page, path: string, url: string): Promise<number> {
  const answer = page.waitForResponse((response) => response.url() === url && response.request().method() === "GET");
  await page.goto(path);
  return (await answer).status();
}

test.describe("Tenant isolation", () => {
  test("403: a recruiter of one unit is refused the organization's other unit and business unit settings", async ({
    app,
    page,
    account,
  }, testInfo) => {
    test.setTimeout(120_000);
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
    const suffix = randomUUID().slice(0, 8);
    const ownName = `Lisboa ${suffix}`;
    const ownUnit = await owner.createUnit(ownName);
    const otherUnit = await owner.createUnit(`Madrid ${suffix}`);
    const recruiter = await owner.createUser("isolated", "member", [{ business_unit_id: ownUnit, role: "recruiter" }]);

    try {
      await signInAs(page, app.monitor.appOrigin, recruiter);
      app.signedIn();
      await app.open("/");

      // The recruiter's one unit, without a menu; no settings page they may not open.
      await expect(page.getByTestId("business-unit-switcher-trigger")).toHaveCount(0);
      await expect(page.getByTestId("business-unit-current-name")).toHaveText(ownName);
      await page.getByTestId("nav-settings").click();
      await expect(page.getByTestId("settings-subnav").getByRole("link")).toHaveText([
        app.t("nav.settingsTeam"),
        app.t("nav.settingsRoles"),
        app.t("nav.settingsMcp"),
        app.t("nav.settingsCareerSite"),
        app.t("nav.settingsCalendar"),
        app.t("nav.settingsInterviewerPools"),
        app.t("nav.settingsAssessments"),
      ]);
      await expect(page.getByTestId("nav-settings-business-units")).toHaveCount(0);
      // A member who may read the directory sees it, without any action.
      await expect(page.getByTestId("page-settings-team")).toBeVisible();
      await expect(page.getByTestId("team-invite")).toHaveCount(0);
      await expect(page.getByTestId("user-actions")).toHaveCount(0);

      // Their own unit opens, with the people who can act in it.
      const ownUrl = apiUrl(app, `v1/business-units/${ownUnit}`);
      const ownMembersUrl = apiUrl(app, `v1/business-units/${ownUnit}/members`);
      await page.goto("/");
      await page.getByTestId("active-unit-open").click();
      await expect(page).toHaveURL(`/business-units/${ownUnit}`);
      await expect(page.getByTestId("business-unit-name")).toHaveText(ownName);
      const self = page.getByTestId(`business-unit-member-${recruiter.id}`);
      await expect(self.getByTestId("business-unit-member-access")).toHaveText(
        app.t("settings.roles.roleNames.recruiter"),
      );
      await expect(
        page.getByTestId("business-unit-members-table").locator('[data-access="organization"]').first(),
      ).toHaveText(app.t("businessUnit.members.organizationAccess"));
      await app.expectGlobalCriteria("businessUnit.title", {
        apiRequests: [ownUrl, ownMembersUrl, apiUrl(app, "v1/users"), ...overviewRequests(app.monitor)],
      });
      await screenshot(page, `business-unit-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));

      // AC 5: the organization's other unit is refused: the `403` page, and the API's `403`.
      const otherUrl = apiUrl(app, `v1/business-units/${otherUnit}`);
      app.monitor.expectErrorResponse({ url: otherUrl, status: 403 });
      expect(await openAndAnswer(page, `/business-units/${otherUnit}`, otherUrl)).toBe(403);
      const forbidden = page.getByTestId("forbidden-page");
      await expect(forbidden.getByRole("heading", { level: 1 })).toHaveText(app.t("errors.forbidden.title"));
      await expect(forbidden).toContainText(app.t("errors.forbidden.description"));
      await expect(page.getByTestId("page-business-unit")).toHaveCount(0);
      // Nothing of the unit was asked for beyond the refused unit itself.
      expect(app.monitor.apiRequests()).not.toContain(apiUrl(app, `v1/business-units/${otherUnit}/members`));
      await app.expectGlobalCriteria("businessUnit.title", {
        apiRequests: [ownUrl, ownMembersUrl, otherUrl, apiUrl(app, "v1/users"), ...overviewRequests(app.monitor)],
      });
      await screenshot(page, `business-unit-403-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));

      // AC 5: business unit settings show the `403` page, without asking the API for the units.
      await page.goto("/settings/business-units");
      await expect(page.getByTestId("forbidden-page")).toBeVisible();
      await expect(page.getByTestId("page-settings-business-units")).toHaveCount(0);
      expect(app.monitor.apiRequests()).not.toContain(apiUrl(app, "v1/business-units?include_archived=true"));
      await app.expectGlobalCriteria("nav.settingsBusinessUnits", {
        apiRequests: [ownUrl, ownMembersUrl, otherUrl, apiUrl(app, "v1/users"), ...overviewRequests(app.monitor)],
      });
      await screenshot(page, `business-units-settings-403-${testInfo.project.name}.png`, (name) =>
        testInfo.outputPath(name),
      );
    } finally {
      await owner.archiveUnit(ownUnit);
      await owner.archiveUnit(otherUnit);
      await owner.dispose();
    }
  });

  test("403: a member without any business unit sees no unit page and is refused them by URL", async ({
    app,
    page,
    account,
  }) => {
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
    const member = await owner.createUser("unassigned", "member");
    await owner.dispose();
    await signInAs(page, app.monitor.appOrigin, member);
    app.signedIn();
    await app.open("/");

    // Without a unit, the unit pages leave the sidebar; the Overview stays.
    await expect(page.getByTestId("active-business-unit-none")).toHaveText(app.t("overview.unit.none"));
    for (const hidden of [
      "nav-jobs",
      "nav-candidates",
      "nav-pipeline",
      "nav-interviews",
      "nav-inbox",
      "nav-documents",
    ]) {
      await expect(page.getByTestId(hidden)).toHaveCount(0);
    }
    for (const shown of ["nav-overview", "nav-settings"]) {
      await expect(page.getByTestId(shown)).toBeVisible();
    }
    // The Overview sends a member without a unit to the menu, never to Jobs.
    await expect(page.getByTestId("empty-state")).toContainText(app.t("overview.empty.description"));
    await expect(page.getByTestId("overview-open-jobs")).toHaveCount(0);

    // The palette offers the same pages.
    await page.keyboard.press("ControlOrMeta+k");
    await expect(page.getByTestId("command-palette")).toBeVisible();
    await expect(page.getByTestId("command-item-nav-settings-business-units")).toHaveCount(0);
    await expect(page.getByTestId("command-item-nav-jobs")).toHaveCount(0);
    await expect(page.getByTestId("command-item-nav-settings-team")).toBeVisible();
    await page.keyboard.press("Escape");

    // Direct visits show the translated `403` page.
    for (const path of ["/jobs", "/settings/business-units"]) {
      await page.goto(path);
      await expect(page.getByTestId("forbidden-page")).toBeVisible();
    }
    await app.expectGlobalCriteria("nav.settingsBusinessUnits");
    await page.getByTestId("forbidden-home-link").click();
    await expect(page).toHaveURL("/");
    await expect(page.getByTestId("page-overview")).toBeVisible();
  });

  test("404: the owner of another organization opening a unit ID of the first gets the not-found page", async ({
    app,
    page,
    account,
  }, testInfo) => {
    const first = await OwnerApi.signIn(app.monitor.appOrigin, account);
    const foreignUnit = await first.anyUnitId();
    await first.dispose();
    const other = otherAccountFor(testInfo.project.name);
    const second = await OwnerApi.signIn(app.monitor.appOrigin, other);
    const ownUnit = await second.anyUnitId();
    await second.dispose();

    await signInAs(page, app.monitor.appOrigin, other);
    app.signedIn();
    await app.open("/");
    const ownUrl = apiUrl(app, `v1/business-units/${ownUnit}`);
    const ownMembersUrl = apiUrl(app, `v1/business-units/${ownUnit}/members`);

    // Their own unit opens.
    expect(await openAndAnswer(page, `/business-units/${ownUnit}`, ownUrl)).toBe(200);
    await expect(page.getByTestId("page-business-unit")).toHaveAttribute("data-business-unit-id", ownUnit);

    // AC 5: the first organization's unit does not exist for them: the not-found page and the API's
    // `404`, the same answer as for an ID no organization has.
    const foreignUrl = apiUrl(app, `v1/business-units/${foreignUnit}`);
    app.monitor.expectErrorResponse({ url: foreignUrl, status: 404 });
    expect(await openAndAnswer(page, `/business-units/${foreignUnit}`, foreignUrl)).toBe(404);
    const notFound = page.getByTestId("page-not-found");
    await expect(notFound.getByRole("heading", { level: 1 })).toHaveText(app.t("errors.notFound.title"));
    await expect(notFound).toContainText(app.t("errors.notFound.description"));
    await expect(page.getByTestId("page-business-unit")).toHaveCount(0);
    await expect(page.getByTestId("forbidden-page")).toHaveCount(0);
    expect(app.monitor.apiRequests()).not.toContain(apiUrl(app, `v1/business-units/${foreignUnit}/members`));
    await app.expectGlobalCriteria("businessUnit.title", {
      apiRequests: [ownUrl, ownMembersUrl, foreignUrl, ...overviewRequests(app.monitor)],
    });
    await screenshot(page, `business-unit-404-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));

    const missing = randomUUID();
    const missingUrl = apiUrl(app, `v1/business-units/${missing}`);
    app.monitor.expectErrorResponse({ url: missingUrl, status: 404 });
    expect(await openAndAnswer(page, `/business-units/${missing}`, missingUrl)).toBe(404);
    await expect(page.getByTestId("page-not-found")).toBeVisible();
  });
});
