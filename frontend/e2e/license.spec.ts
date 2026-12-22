/**
 * The License page and the module-aware Enterprise UI (enterprise license spec §9 S3), against the
 * real API through the one-origin static server.
 *
 * - The Enterprise scenarios sign in to the organizations the global setup licenses with the
 *   committed fixture keys (`fixtures/licenses.ts`): fully licensed, expired, and without
 *   `white_label_rpo`. The configured keys end with one tampered key.
 * - The Community scenario runs against the default Community server.
 *
 * Runs in every project: `en-US` and `pt-BR`, Light and Dark.
 */

import type { Page } from "@playwright/test";

import { E2E_LICENSE_KEY } from "./fixtures/licenses";
import { enterpriseAccountFor, expiredLicenseAccountFor, noWhiteLabelAccountFor } from "./support/accounts";
import { type AppDriver, test as appTest, expect } from "./support/app-test";
import { useOwnClientAddress } from "./support/client-address";
import { enterpriseAppOrigin } from "./support/editions";
import { OwnerApi, signInAs } from "./support/team-api";
import { randomUUID } from "node:crypto";

/** The modules in the order of spec §6.5. */
const ENTERPRISE_MODULES = [
  "sso_saml",
  "white_label_rpo",
  "outcome_ledger",
  "enterprise_country_packs",
  "advanced_compliance_exports",
] as const;

/** The tampered key is the last one configured; positions start at 1. */
const TAMPERED_POSITION = E2E_LICENSE_KEY.split(",").length;

async function screenshot(page: Page, name: string, outputPath: (name: string) => string): Promise<void> {
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await page.screenshot({ path: outputPath(name), fullPage: true });
}

function licenseUrl(app: AppDriver): string {
  return new URL("v1/license", app.monitor.apiBase).toString();
}

async function openLicensePage(app: AppDriver): Promise<void> {
  await app.open("/settings/license");
  await expect(app.page.getByTestId("page-settings-license")).toBeVisible();
  await expect(app.page.getByTestId("license-status")).toBeVisible();
}

async function expectModules(page: Page, isOn: (module: string) => boolean): Promise<void> {
  for (const module of ENTERPRISE_MODULES) {
    await expect(page.getByTestId(`license-module-${module}`)).toHaveAttribute("data-active", String(isOn(module)));
  }
}

/** Opens the invite dialog of a `member` and the role list of a new external-client unit. */
async function openExternalClientRoles(app: AppDriver): Promise<string> {
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, app.account);
  let unit: string;
  try {
    unit = await owner.createUnit(`Client ${randomUUID().slice(0, 8)}`, { externalClient: true });
  } finally {
    await owner.dispose();
  }
  const { page } = app;
  await app.open("/settings/team");
  await page.getByTestId("team-invite").click();
  await expect(page.getByTestId("invite-dialog")).toBeVisible();
  await page.getByTestId("field-org-role").click();
  await page.getByTestId("org-role-option-member").click();
  await page.getByTestId(`membership-role-${unit}`).click();
  await expect(page.getByTestId(`membership-option-${unit}-recruiter`)).toBeVisible();
  return unit;
}

const licensedTest = appTest.extend({
  // biome-ignore lint/correctness/noEmptyPattern: Playwright requires a destructured fixture parameter.
  account: async ({}, use, testInfo) => {
    await use(enterpriseAccountFor(testInfo.project.name));
  },
});

licensedTest.describe("License (Enterprise, fully licensed)", () => {
  licensedTest.use({ baseURL: enterpriseAppOrigin() });
  licensedTest.beforeEach(async ({ page }) => {
    await useOwnClientAddress(page);
  });

  licensedTest("shows the valid license, its modules, and the rejected key", async ({ app }, testInfo) => {
    const { page, account } = app;
    await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
    await openLicensePage(app);
    await expect(page.getByTestId("nav-settings-license")).toBeVisible();

    const status = page.getByTestId("license-status");
    await expect(status).toHaveAttribute("data-state", "valid");
    await expect(status).toHaveAttribute("data-edition", "enterprise");
    await expect(status).toHaveAttribute("data-expires-soon", "false");
    await expect(page.getByTestId("license-licensee")).toHaveText(account.organizationName ?? "");
    await expect(page.getByTestId("license-tier")).toHaveText("enterprise");
    await expect(page.getByTestId("license-issued-at").locator("time")).toHaveAttribute("datetime", /^2026-01-01T/);
    await expect(page.getByTestId("license-expires-at").locator("time")).toHaveAttribute("datetime", /^2099-01-01T/);
    // Other scenarios add users to this organization, so only the maximum is fixed.
    await expect(page.getByTestId("license-seats")).toContainText("100");
    await expect(page.getByTestId("license-test-badge")).toHaveText(app.t("settings.license.details.testLicense"));
    await expectModules(page, () => true);

    const rejected = page.getByTestId(`license-rejected-key-${TAMPERED_POSITION}`);
    await expect(rejected).toHaveAttribute("data-reason", "bad_signature");

    const id = (await page.getByTestId("license-id-value").textContent()) ?? "";
    expect(id).toMatch(/^11ce0000-/);
    await page.getByTestId("license-copy-id").click();
    await expect(page.getByTestId("license-copy-id")).toHaveText(app.t("settings.license.details.copied"));
    expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(id);

    await app.expectGlobalCriteria("nav.settingsLicense", { apiRequests: [licenseUrl(app)] });
    await screenshot(page, "license-valid.png", (name) => testInfo.outputPath(name));
  });

  licensedTest("offers client reviewer in an external-client unit", async ({ app }) => {
    const unit = await openExternalClientRoles(app);
    await expect(app.page.getByTestId(`membership-option-${unit}-client_reviewer`)).toBeVisible();
  });

  licensedTest("hides the page from a member and shows the 403 page", async ({ app }, testInfo) => {
    const { page } = app;
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, app.account);
    let member: Awaited<ReturnType<OwnerApi["createUser"]>>;
    try {
      const unit = await owner.createUnit(`License ${randomUUID().slice(0, 8)}`);
      member = await owner.createUser("license-member", "member", [{ business_unit_id: unit, role: "recruiter" }]);
    } finally {
      await owner.dispose();
    }
    await signInAs(page, app.monitor.appOrigin, member);
    app.signedIn();

    await app.open("/settings/license");
    await expect(page.getByTestId("forbidden-page")).toBeVisible();
    await expect(page.getByTestId("page-settings-license")).toHaveCount(0);
    await expect(page.getByTestId("nav-settings-license")).toHaveCount(0);
    await screenshot(page, "license-forbidden.png", (name) => testInfo.outputPath(name));
  });
});

const expiredTest = appTest.extend({
  // biome-ignore lint/correctness/noEmptyPattern: Playwright requires a destructured fixture parameter.
  account: async ({}, use, testInfo) => {
    await use(expiredLicenseAccountFor(testInfo.project.name));
  },
});

expiredTest.describe("License (Enterprise, expired)", () => {
  expiredTest.use({ baseURL: enterpriseAppOrigin() });
  expiredTest.beforeEach(async ({ page }) => {
    await useOwnClientAddress(page);
  });

  expiredTest("shows the expired banner with every module off", async ({ app }, testInfo) => {
    const { page } = app;
    await openLicensePage(app);
    const status = page.getByTestId("license-status");
    await expect(status).toHaveAttribute("data-state", "expired");
    await expect(status).toHaveAttribute("data-edition", "community");
    await expect(status).toContainText(app.t("settings.license.status.expired.title"));
    await expect(page.getByTestId("license-expires-at").locator("time")).toHaveAttribute("datetime", /^2026-02-01T/);
    await expectModules(page, () => false);
    await app.expectGlobalCriteria("nav.settingsLicense", { apiRequests: [licenseUrl(app)] });
    await screenshot(page, "license-expired.png", (name) => testInfo.outputPath(name));
  });

  expiredTest("does not offer client reviewer", async ({ app }) => {
    const unit = await openExternalClientRoles(app);
    await expect(app.page.getByTestId(`membership-option-${unit}-client_reviewer`)).toHaveCount(0);
  });
});

const noWhiteLabelTest = appTest.extend({
  // biome-ignore lint/correctness/noEmptyPattern: Playwright requires a destructured fixture parameter.
  account: async ({}, use, testInfo) => {
    await use(noWhiteLabelAccountFor(testInfo.project.name));
  },
});

noWhiteLabelTest.describe("License (Enterprise, without white label)", () => {
  noWhiteLabelTest.use({ baseURL: enterpriseAppOrigin() });
  noWhiteLabelTest.beforeEach(async ({ page }) => {
    await useOwnClientAddress(page);
  });

  noWhiteLabelTest("shows the module off", async ({ app }) => {
    await openLicensePage(app);
    await expect(app.page.getByTestId("license-status")).toHaveAttribute("data-state", "valid");
    await expectModules(app.page, (module) => module !== "white_label_rpo");
  });
});

appTest.describe("License (Community)", () => {
  appTest.beforeEach(async ({ page }) => {
    await useOwnClientAddress(page);
  });

  appTest("says this server is the Community Edition", async ({ app }, testInfo) => {
    const { page } = app;
    await openLicensePage(app);
    await expect(page.getByTestId("license-status")).toHaveAttribute("data-state", "community_build");
    await expect(page.getByTestId("license-details")).toHaveCount(0);
    await expectModules(page, () => false);
    await app.expectGlobalCriteria("nav.settingsLicense", { apiRequests: [licenseUrl(app)] });
    await screenshot(page, "license-community.png", (name) => testInfo.outputPath(name));
  });
});
