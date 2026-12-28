/**
 * Business units, the business unit switcher, the Roles page, and the `403` page (multi-tenant
 * workspaces spec §11 S5), against the real API through the one-origin static server. Each project
 * signs in as the owner of its own organization (`support/global-setup.ts`). Runs in every project:
 * `en-US` and `pt-BR`, Light and Dark.
 */

import type { Locator, Page, Route } from "@playwright/test";

import { STORAGE_KEYS } from "../src/lib/preferences";
import { type AppDriver, expect, test } from "./support/app-test";
import { createActiveUnit, createOpenJob } from "./support/career-journey";
import { loseAnswer } from "./support/lost-answer";
import { overviewRequests } from "./support/overview";
import { OwnerApi } from "./support/team-api";
import { randomUUID } from "node:crypto";

/** A valid CNPJ from the API's published test vectors, and the same number with a wrong check digit. */
const VALID_CNPJ = "07.195.358/0001-66";
const INVALID_CNPJ = "07.195.358/0001-67";

/** The API URLs a scenario makes the page call, besides the session check and the readiness probe. */
class ApiCalls {
  readonly urls = new Set<string>();

  constructor(private readonly app: AppDriver) {}

  url(path: string): string {
    return new URL(path, this.app.monitor.apiBase).toString();
  }

  add(path: string): string {
    const url = this.url(path);
    this.urls.add(url);
    return url;
  }

  get list(): string[] {
    return [...this.urls];
  }
}

async function screenshot(page: Page, name: string, outputPath: (name: string) => string): Promise<void> {
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await page.screenshot({ path: outputPath(name), fullPage: true });
}

/** Picks an option of a Radix select by its test ID. */
async function choose(page: Page, triggerTestId: string, optionTestId: string): Promise<void> {
  await page.getByTestId(triggerTestId).click();
  const option = page.getByTestId(optionTestId);
  await option.scrollIntoViewIfNeeded();
  await option.click();
  await expect(option).toBeHidden();
}

/** The table row of the unit named `name`. */
function rowNamed(page: Page, name: string): Locator {
  return page
    .getByTestId(/^business-unit-row-[0-9a-f-]{36}$/)
    .filter({ has: page.getByTestId("business-unit-row-name").getByText(name, { exact: true }) });
}

async function unitId(row: Locator): Promise<string> {
  const testId = (await row.getAttribute("data-testid")) ?? "";
  return testId.replace("business-unit-row-", "");
}

/** Opens the create dialog and fills the name and the country. */
async function startCreate(app: AppDriver, name: string, country: string): Promise<Locator> {
  const { page } = app;
  await page.getByTestId("business-unit-create").click();
  const dialog = page.getByTestId("business-unit-dialog");
  await expect(dialog).toBeVisible();
  await expect(dialog.getByRole("heading")).toHaveText(app.t("settings.businessUnits.form.createTitle"));
  await page.getByTestId("field-name").fill(name);
  await choose(page, "field-country", `country-option-${country}`);
  await expect(page.getByTestId("field-country")).toHaveText(app.t(`common.countries.${country}`));
  return dialog;
}

/** Submits the dialog's form and waits for the API's answer. */
async function submit(app: AppDriver, method: string, url: string): Promise<number> {
  const { page } = app;
  const answer = page.waitForResponse((response) => response.url() === url && response.request().method() === method);
  await page.getByTestId("business-unit-submit").click();
  return (await answer).status();
}

/** Confirms the archive or unarchive dialog and waits for the API's answer. */
async function confirmArchive(app: AppDriver, row: Locator, archive: boolean, calls: ApiCalls): Promise<void> {
  const { page } = app;
  const id = await unitId(row);
  const name = (await row.getByTestId("business-unit-row-name").textContent()) ?? "";
  await row.getByTestId(archive ? "business-unit-archive" : "business-unit-unarchive").click();
  const dialog = page.getByTestId("business-unit-archive-dialog");
  await expect(dialog).toBeVisible();
  await expect(dialog.getByRole("heading")).toHaveText(
    app.t(archive ? "settings.businessUnits.archiveDialog.title" : "settings.businessUnits.unarchiveDialog.title", {
      name,
    }),
  );
  const url = calls.add(`v1/business-units/${id}/${archive ? "archive" : "unarchive"}`);
  app.monitor.expectFailedRequest(url);
  await loseAnswer(page, {
    url: url,
    method: "POST",
    act: () => page.getByTestId("business-unit-archive-confirm").click(),
    message: page.getByTestId("business-unit-archive-error"),
    text: app.t("errors.unconfirmed"),
  });
  const answer = page.waitForResponse((response) => response.url() === url && response.request().method() === "POST");
  await page.getByTestId("business-unit-archive-confirm").click();
  expect((await answer).status()).toBe(200);
  await expect(dialog).toBeHidden();
  await expect(row.getByTestId("business-unit-row-status")).toHaveText(
    app.t(archive ? "settings.businessUnits.status.archived" : "settings.businessUnits.status.active"),
  );
}

/** The Overview's active unit: name, country from the bundle, currency and distance unit from `Intl`. */
async function expectActiveUnit(
  app: AppDriver,
  unit: { name: string; country: string; currency: string; distance: "km" | "mi" },
): Promise<void> {
  const { page, locale } = app;
  await expect(page.getByTestId("active-unit-name")).toHaveText(unit.name);
  await expect(page.getByTestId("active-unit-country-name")).toHaveText(app.t(`common.countries.${unit.country}`));
  await expect(page.getByTestId("active-unit-currency-code")).toHaveText(unit.currency);
  await expect(page.getByTestId("active-unit-currency-name")).toHaveText(
    new Intl.DisplayNames([locale], { type: "currency" }).of(unit.currency) ?? "",
  );
  await expect(page.getByTestId("active-unit-distance-code")).toHaveText(unit.distance);
  const intlUnit = unit.distance === "km" ? "kilometer" : "mile";
  const distanceName = new Intl.NumberFormat(locale, { style: "unit", unit: intlUnit, unitDisplay: "long" })
    .formatToParts(2)
    .find((part) => part.type === "unit")?.value;
  await expect(page.getByTestId("active-unit-distance-name")).toHaveText(distanceName ?? "");
  await expect(page.getByTestId("business-unit-current-name")).toHaveText(unit.name);
}

/** Picks a unit in the sidebar's business unit switcher. */
async function switchTo(app: AppDriver, id: string): Promise<void> {
  const { page } = app;
  await page.getByTestId("business-unit-switcher-trigger").click();
  const menu = page.getByTestId("business-unit-menu");
  await expect(menu).toBeVisible();
  await page.getByTestId(`business-unit-option-${id}`).click();
  await expect(menu).toBeHidden();
}

/**
 * Serves the real `GET /v1/me` with the signed-in owner turned into a member with only the given
 * organization permissions and no unit permissions, optionally in one business unit only. The real
 * session and every other API call stay as they are; only what the app reads about the user's
 * permissions and units changes. Real members, recruiters, and the `403` page they get are in
 * `tenant-isolation.spec.ts`; this stub remains only for a permission set no Community Edition
 * role has (a user who may open no settings page at all is only a client reviewer, an Enterprise
 * role).
 */
async function actAsMember(
  page: Page,
  sessionUrl: string,
  organizationPermissions: string[],
  { oneUnit = false }: { oneUnit?: boolean } = {},
): Promise<void> {
  await page.route(sessionUrl, async (route: Route) => {
    const response = await route.fetch();
    if (response.status() !== 200) {
      await route.fulfill({ response });
      return;
    }
    const me = (await response.json()) as {
      business_units: { id: string; name: string; archived: boolean }[];
      user: { org_role: string };
      permissions: { organization: string[]; business_units: Record<string, string[]> };
    };
    me.user.org_role = "member";
    if (oneUnit) {
      me.business_units = me.business_units.filter((unit) => !unit.archived).slice(0, 1);
    }
    me.permissions.organization = organizationPermissions;
    me.permissions.business_units = Object.fromEntries(
      Object.keys(me.permissions.business_units).map((id) => [id, ["business_unit.read"]]),
    );
    await route.fulfill({ response, json: me });
  });
}

test.describe("Business units", () => {
  test("an owner creates a BR and a US unit, sees the CNPJ checksum error, switches between them, and archives one", async ({
    app,
    page,
  }, testInfo) => {
    test.setTimeout(120_000);
    const calls = new ApiCalls(app);
    const listUrl = calls.add("v1/business-units?include_archived=true");
    const createUrl = calls.add("v1/business-units");
    calls.add("v1/countries");
    // The Settings link opens the Team page first, which lists the users and the invitations.
    calls.add("v1/users");
    calls.add("v1/invitations");
    const suffix = randomUUID().slice(0, 8);
    const brName = `Acme Brasil ${suffix}`;
    const usName = `Acme US ${suffix}`;

    // AC 3: the page lists the organization's units, the bootstrap unit among them.
    await app.open("/settings/business-units");
    const pageRoot = page.getByTestId("page-settings-business-units");
    await expect(pageRoot.getByRole("heading", { level: 1 })).toHaveText(app.t("nav.settingsBusinessUnits"));
    await expect(page.getByTestId("nav-settings-business-units")).toHaveAttribute("aria-current", "page");
    await expect(page.getByTestId(/^business-unit-row-/).first()).toBeVisible();
    await expect(page.getByTestId("business-units-table").getByRole("columnheader")).toHaveText([
      app.t("settings.businessUnits.columns.name"),
      app.t("settings.businessUnits.columns.country"),
      app.t("settings.businessUnits.columns.taxId"),
      app.t("settings.businessUnits.columns.currency"),
      app.t("settings.businessUnits.columns.distance"),
      app.t("settings.businessUnits.columns.status"),
      app.t("settings.businessUnits.columns.actions"),
    ]);
    await app.expectGlobalCriteria("nav.settingsBusinessUnits", { apiRequests: [listUrl] });
    await screenshot(page, `business-units-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));

    // AC 3 and AC 6: a BR unit. The country prefills BRL and km from `GET /v1/countries`, and the
    // tax ID field is labelled CNPJ. A wrong check digit gets the translated checksum error.
    await startCreate(app, brName, "BR");
    await expect(page.getByTestId("field-currency")).toHaveValue("BRL");
    await expect(page.getByTestId("field-distance")).toHaveText(app.t("settings.businessUnits.distanceUnits.km"));
    await expect(page.getByTestId("field-tax-id")).toHaveAttribute("data-tax-id-kind", "cnpj");
    await expect(page.getByLabel(app.t("settings.businessUnits.taxIdKinds.cnpj"), { exact: true })).toBeVisible();
    await page.getByTestId("field-tax-id").fill(INVALID_CNPJ);
    app.monitor.expectErrorResponse({ url: createUrl, status: 422 });
    expect(await submit(app, "POST", createUrl)).toBe(422);
    const taxIdError = page.getByTestId("field-tax-id-error");
    await expect(taxIdError).toHaveText(app.t("settings.businessUnits.serverErrors.tax_id.invalid_checksum"));
    await expect(page.getByTestId("field-tax-id")).toHaveAttribute("aria-invalid", "true");
    await expect(page.getByTestId("field-tax-id")).toBeFocused();
    await app.expectGlobalCriteria("nav.settingsBusinessUnits", { apiRequests: calls.list });
    await screenshot(page, `business-unit-cnpj-error-${testInfo.project.name}.png`, (name) =>
      testInfo.outputPath(name),
    );

    await page.getByTestId("field-tax-id").fill(VALID_CNPJ);
    expect(await submit(app, "POST", createUrl)).toBe(201);
    await expect(page.getByTestId("business-unit-dialog")).toBeHidden();
    const brRow = rowNamed(page, brName);
    await expect(brRow.getByTestId("business-unit-row-tax-id")).toHaveText("07195358000166");
    await expect(brRow.getByTestId("business-unit-row-currency")).toHaveText("BRL");
    await expect(brRow.getByTestId("business-unit-row-distance")).toHaveText("km");
    await expect(brRow.getByTestId("business-unit-row-country")).toHaveText(app.t("common.countries.BR"));

    // A US unit: USD and mi, the tax ID field labelled EIN and left empty.
    await startCreate(app, usName, "US");
    await expect(page.getByTestId("field-currency")).toHaveValue("USD");
    await expect(page.getByTestId("field-distance")).toHaveText(app.t("settings.businessUnits.distanceUnits.mi"));
    await expect(page.getByTestId("field-tax-id")).toHaveAttribute("data-tax-id-kind", "ein");
    await expect(page.getByLabel(app.t("settings.businessUnits.taxIdKinds.ein"), { exact: true })).toBeVisible();
    expect(await submit(app, "POST", createUrl)).toBe(201);
    await expect(page.getByTestId("business-unit-dialog")).toBeHidden();
    const usRow = rowNamed(page, usName);
    await expect(usRow.getByTestId("business-unit-row-tax-id")).toHaveText(app.t("settings.businessUnits.noTaxId"));
    const brId = await unitId(brRow);
    const usId = await unitId(usRow);

    // AC 3: edit. The dialog starts from the unit's values; the change is sent with PATCH.
    await usRow.getByTestId("business-unit-edit").click();
    await expect(page.getByTestId("business-unit-dialog").getByRole("heading")).toHaveText(
      app.t("settings.businessUnits.form.editTitle"),
    );
    await expect(page.getByTestId("field-name")).toHaveValue(usName);
    await expect(page.getByTestId("field-currency")).toHaveValue("USD");
    await page.getByTestId("field-external-client").click();
    expect(await submit(app, "PATCH", calls.add(`v1/business-units/${usId}`))).toBe(200);
    await expect(page.getByTestId("business-unit-dialog")).toBeHidden();
    await expect(usRow.getByTestId("business-unit-row-external")).toHaveText(
      app.t("settings.businessUnits.externalClient"),
    );

    // AC 1 and AC 2: the switcher lists the new units, the US one marked as an external client,
    // and the Overview shows the active unit's regional settings, formatted for the locale.
    await page.getByTestId("nav-overview").click();
    await expect(page.getByTestId("page-overview")).toBeVisible();
    await switchTo(app, brId);
    await expectActiveUnit(app, { name: brName, country: "BR", currency: "BRL", distance: "km" });
    await page.getByTestId("business-unit-switcher-trigger").click();
    await expect(page.getByTestId(`business-unit-option-external-${usId}`)).toHaveText(
      app.t("settings.businessUnits.externalClient"),
    );
    await page.keyboard.press("Escape");
    await expect(page.getByTestId("business-unit-menu")).toBeHidden();
    await app.expectGlobalCriteria("nav.overview", { apiRequests: [...calls.list, ...overviewRequests(app.monitor)] });
    await screenshot(page, `overview-br-unit-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));

    await switchTo(app, usId);
    await expectActiveUnit(app, { name: usName, country: "US", currency: "USD", distance: "mi" });
    await expect(page.getByTestId("active-unit-external")).toHaveText(app.t("settings.businessUnits.externalClient"));
    await screenshot(page, `overview-us-unit-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));

    // AC 1: the active unit is kept for this user in `localStorage`, across a reload.
    const userId = await page.evaluate(() =>
      Object.keys(localStorage)
        .find((key) => key.startsWith("veytor.activeBusinessUnit."))
        ?.replace("veytor.activeBusinessUnit.", ""),
    );
    expect(userId).toMatch(/^[0-9a-f-]{36}$/);
    expect(await page.evaluate((key) => localStorage.getItem(key), `veytor.activeBusinessUnit.${userId}`)).toBe(usId);
    await page.reload();
    await expectActiveUnit(app, { name: usName, country: "US", currency: "USD", distance: "mi" });

    // AC 3: archive and unarchive, each after a confirmation. An archived unit leaves the switcher.
    await page.getByTestId("nav-settings").click();
    await page.getByTestId("nav-settings-business-units").click();
    await expect(page).toHaveURL("/settings/business-units");
    await confirmArchive(app, usRow, true, calls);
    await page.getByTestId("business-unit-switcher-trigger").click();
    await expect(page.getByTestId(`business-unit-option-${brId}`)).toBeVisible();
    await expect(page.getByTestId(`business-unit-option-${usId}`)).toHaveCount(0);
    await page.keyboard.press("Escape");
    await confirmArchive(app, usRow, false, calls);
    await app.expectGlobalCriteria("nav.settingsBusinessUnits", {
      apiRequests: [...calls.list, ...overviewRequests(app.monitor)],
    });

    // Leave the organization as it was: both units archived.
    await confirmArchive(app, usRow, true, calls);
    await confirmArchive(app, brRow, true, calls);
  });

  test("archiving a unit takes its public job page offline until it is unarchived", async ({
    app,
    page,
    account,
    browser,
  }) => {
    test.setTimeout(120_000);
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
    const visitor = await browser.newContext({ baseURL: app.monitor.appOrigin, colorScheme: app.theme });
    try {
      await visitor.addInitScript(({ key, locale }) => localStorage.setItem(key, locale), {
        key: STORAGE_KEYS.locale,
        locale: app.locale,
      });
      await app.signIn();
      const unit = await createActiveUnit(app, owner);
      const job = await createOpenJob(app, unit, `Archived unit role ${randomUUID().slice(0, 8)}`);
      const publicPage = await visitor.newPage();
      const path = `/careers/${account.organizationSlug}/jobs/${job.id}`;
      const online = publicPage.getByTestId("careers-job");
      await publicPage.goto(path);
      await expect(online).toBeVisible();

      const calls = new ApiCalls(app);
      await app.open("/settings/business-units");
      const row = page.getByTestId(`business-unit-row-${unit}`);
      await confirmArchive(app, row, true, calls);
      await publicPage.goto(path);
      await expect(publicPage.getByTestId("careers-not-found")).toHaveText(app.t("jobs.careers.notFoundTitle"));
      await expect(online).toHaveCount(0);

      await confirmArchive(app, row, false, calls);
      await publicPage.goto(path);
      await expect(online).toBeVisible();

      // Leave the organization as it was.
      await confirmArchive(app, row, true, calls);
    } finally {
      await visitor.close();
      await owner.dispose();
    }
  });

  test("the Roles page shows the role matrix read-only, with client reviewer marked Enterprise", async ({
    app,
    page,
  }, testInfo) => {
    const rolesUrl = new URL("v1/roles", app.monitor.apiBase).toString();
    await app.open("/settings/roles");
    const matrix = page.getByTestId("roles-matrix");
    await expect(matrix).toBeVisible();
    await expect(page.getByTestId("page-settings-roles").getByRole("heading", { level: 1 })).toHaveText(
      app.t("nav.settingsRoles"),
    );

    // Every role is a column, named in the locale.
    for (const role of ["owner", "admin", "member", "recruiter", "hiring_manager", "interviewer", "client_reviewer"]) {
      await expect(page.getByTestId(`role-column-${role}`)).toContainText(app.t(`settings.roles.roleNames.${role}`));
    }
    // AC 4: the E2E API is the Community Edition (`Me.edition`), so client reviewer is Enterprise only.
    await expect(page.getByTestId("role-enterprise-badge-client_reviewer")).toContainText(
      app.t("settings.roles.enterprise"),
    );
    await expect(page.getByTestId("role-inactive-badge-client_reviewer")).toHaveText(app.t("settings.roles.inactive"));
    await expect(page.getByTestId("roles-enterprise-note")).toHaveText(app.t("settings.roles.inactiveNote"));
    await expect(page.locator('[data-testid^="role-enterprise-badge-"]')).toHaveCount(1);

    // The matrix of spec §6.2: a few grants and refusals.
    const cell = (permission: string, role: string) => page.getByTestId(`role-cell-${permission}-${role}`);
    await expect(cell("business_units.manage", "owner")).toHaveAttribute("data-granted", "true");
    await expect(cell("business_units.manage", "member")).toHaveAttribute("data-granted", "false");
    await expect(cell("owners.manage", "admin")).toHaveAttribute("data-granted", "false");
    await expect(cell("jobs.manage", "recruiter")).toHaveAttribute("data-granted", "true");
    await expect(cell("candidates.pii.read", "client_reviewer")).toHaveAttribute("data-granted", "false");
    await expect(page.getByTestId("role-permission-candidates.pii.read")).toContainText(
      app.t("settings.roles.permissions.candidates.pii.read"),
    );

    // Read-only: nothing in the matrix can be changed.
    await expect(matrix.locator("input, button, select, textarea, [role='checkbox'], [role='switch']")).toHaveCount(0);
    // At 1280 px the whole matrix fits: the last role column needs no sideways scrolling.
    expect(page.viewportSize()?.width).toBe(1280);
    await expect(page.getByTestId("role-column-client_reviewer")).toBeInViewport({ ratio: 1 });
    const overflow = await matrix.evaluate((table) => {
      const container = table.parentElement as HTMLElement;
      return container.scrollWidth - container.clientWidth;
    });
    expect(overflow).toBe(0);
    await app.expectGlobalCriteria("nav.settingsRoles", { apiRequests: [rolesUrl] });
    await screenshot(page, `roles-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
  });
});

test.describe("Permissions in navigation", () => {
  test("a member with no settings permission reaches only their calendar under Settings", async ({ app, page }) => {
    await actAsMember(page, app.monitor.sessionUrl(), ["organization.read"], { oneUnit: true });
    await app.open("/");
    await expect(page.getByTestId("nav-settings")).toBeVisible();

    // AC 1: with one unit, the switcher shows it without a menu.
    const switcher = page.getByTestId("business-unit-switcher");
    await expect(switcher).toBeVisible();
    await expect(page.getByTestId("business-unit-switcher-trigger")).toHaveCount(0);
    await expect(switcher.getByRole("button")).toHaveCount(0);
    await expect(page.getByTestId("business-unit-current-name")).not.toBeEmpty();
    await expect(page.getByTestId("active-unit-name")).toHaveText(
      (await page.getByTestId("business-unit-current-name").textContent()) ?? "",
    );
    await page.goto("/settings");
    await expect(page).toHaveURL("/settings/calendar");
    await expect(page.getByTestId("page-calendar")).toBeVisible();
    await expect(page.getByTestId("settings-subnav").getByRole("link")).toHaveText([app.t("nav.settingsCalendar")]);
    await page.goto("/settings/roles");
    await expect(page.getByTestId("forbidden-page")).toBeVisible();
    await app.expectGlobalCriteria("nav.settingsRoles", {
      // What the calendar page reads.
      apiRequests: ["v1/me/calendar-connection", "v1/me/scheduling-preferences"].map((path) =>
        new URL(path, app.monitor.apiBase).toString(),
      ),
    });
  });
});
