import type { Locator, Page } from "@playwright/test";

import { type AppDriver, expect, test } from "./support/app-test";
import { focusRingUsesRingToken } from "./support/audits";
import { candidatesListRequests } from "./support/candidates";
import { interviewsListRequests } from "./support/interviews-list";
import { jobsListRequests } from "./support/jobs-list";
import { type AppLocale, translate } from "./support/locale-bundles";
import { overviewRequests } from "./support/overview";

type RouteCase = {
  key: string;
  path: string;
  testId: string;
  headingKey: string;
  emptyPrefix: string;
  breadcrumbGroupKey: string;
  /** The sidebar link that is active on this route. */
  sidebarNav: string;
};

/**
 * `/jobs` and `/candidates` list the active business unit's jobs and candidates (job requisitions
 * spec §9 S5; consent, privacy, and AI audit spec §9 S9). The owner's default unit has none, so
 * each shows the same heading and empty state as a route shell, after one request for the list,
 * which every audit below declares.
 */
const WORKSPACE_ROUTES: readonly RouteCase[] = (["jobs", "candidates", "pipeline", "interviews"] as const).map(
  (key) => ({
    key,
    path: `/${key}`,
    testId: `page-${key}`,
    headingKey: `nav.${key}`,
    emptyPrefix: key,
    breadcrumbGroupKey: "nav.groups.workspace",
    sidebarNav: `nav-${key}`,
  }),
);

/**
 * Every settings page has its own spec now: Team in `team.spec.ts`, Business units and Roles in
 * `business-units.spec.ts`. Here only the Settings link, the redirect, and the sub-nav are checked.
 */
const ALL_ROUTES = WORKSPACE_ROUTES;

/** Every settings page an owner may open, in sub-nav order. */
const SETTINGS_PAGES = [
  { testId: "nav-settings-team", labelKey: "nav.settingsTeam" },
  { testId: "nav-settings-business-units", labelKey: "nav.settingsBusinessUnits" },
  { testId: "nav-settings-roles", labelKey: "nav.settingsRoles" },
  { testId: "nav-settings-api-keys", labelKey: "nav.settingsApiKeys" },
  { testId: "nav-settings-mcp", labelKey: "nav.settingsMcp" },
  { testId: "nav-settings-messaging", labelKey: "nav.settingsMessaging" },
  { testId: "nav-settings-ai", labelKey: "nav.settingsAi" },
  { testId: "nav-settings-privacy", labelKey: "nav.settingsPrivacy" },
  { testId: "nav-settings-career-site", labelKey: "nav.settingsCareerSite" },
  { testId: "nav-settings-calendar", labelKey: "nav.settingsCalendar" },
  { testId: "nav-settings-interviewer-pools", labelKey: "nav.settingsInterviewerPools" },
  { testId: "nav-settings-assessments", labelKey: "nav.settingsAssessments" },
  { testId: "nav-settings-license", labelKey: "nav.settingsLicense" },
] as const;

/**
 * The list requests the workspace pages send: `/jobs` and `/candidates` list the active unit's jobs
 * and candidates (none for the owner's default unit), and the Overview reads its own, so every audit declares them.
 * `/interviews` also lists the user's own interviews.
 */
function listRequests(monitor: AppDriver["monitor"]): string[] {
  return [
    ...jobsListRequests(monitor),
    ...candidatesListRequests(monitor),
    ...interviewsListRequests(monitor),
    new URL("v1/me/interviews", monitor.apiBase).toString(),
    ...overviewRequests(monitor),
  ];
}

/** `GET /v1/roles`, which the Roles page calls. */
function rolesUrl(app: AppDriver): string {
  return new URL("v1/roles", app.monitor.apiBase).toString();
}

/** `GET /v1/users` and `GET /v1/invitations`, which the Team page calls for an owner. */
function teamUrls(app: AppDriver): string[] {
  return ["v1/users", "v1/invitations"].map((path) => new URL(path, app.monitor.apiBase).toString());
}

/** The Team page, opened from the Settings link or the redirect, with the breadcrumb and the active links. */
async function expectTeamPage(app: AppDriver): Promise<void> {
  const { page } = app;
  const root = page.getByTestId("page-settings-team");
  await expect(root).toBeVisible();
  await expect(root.getByRole("heading", { level: 1 })).toHaveText(app.t("nav.settingsTeam"));
  await expect(page.getByTestId("team-users-table")).toBeVisible();
  await expect(page.getByTestId("breadcrumb")).toHaveText(
    new RegExp(`${app.t("nav.settings")}\\s*${app.t("nav.settingsTeam")}`),
  );
  await expect(page.getByTestId("nav-settings")).toHaveAttribute("aria-current", "page");
  await expect(page.getByTestId("app-sidebar").locator('[aria-current="page"]')).toHaveCount(1);
}

/** AC-R1: the root test ID, the heading, and exactly one empty state with icon, title, and description. */
async function expectRouteShell(app: AppDriver, route: RouteCase): Promise<void> {
  const { page } = app;
  const root = page.getByTestId(route.testId);
  await expect(root).toBeVisible();
  await expect(root.getByRole("heading", { level: 1 })).toHaveText(app.t(route.headingKey));
  if (route.key === "pipeline") {
    await expect(root.getByTestId("pipeline-no-jobs")).toHaveText(app.t("pipeline.noJobs"));
    await expect(root.getByTestId("pipeline-no-jobs-action")).toHaveText(app.t("pipeline.noJobsAction"));
  } else {
    const emptyState = root.getByTestId("empty-state");
    await expect(emptyState).toHaveCount(1);
    await expect(emptyState.locator("svg")).toBeVisible();
    await expect(emptyState.getByRole("heading")).toHaveText(app.t(`${route.emptyPrefix}.empty.title`));
    await expect(
      emptyState.getByText(
        app.t(
          route.key === "interviews" ? "interviews.empty.description" : `${route.emptyPrefix}.empty.descriptionManage`,
        ),
      ),
    ).toBeVisible();
  }

  await expect(page.getByTestId("breadcrumb")).toHaveText(
    new RegExp(`${app.t(route.breadcrumbGroupKey)}\\s*${app.t(route.headingKey)}`),
  );
  await expect(page.getByTestId(route.sidebarNav)).toHaveAttribute("aria-current", "page");
  await expect(page.getByTestId("app-sidebar").locator('[aria-current="page"]')).toHaveCount(1);
  await expectWholeTitle(page, root.getByRole("heading", { level: 1 }));
}

/** At a tablet width, the header's actions make room for the title instead of covering it. */
async function expectWholeTitle(page: Page, title: Locator): Promise<void> {
  const original = page.viewportSize();
  await page.setViewportSize({ width: 768, height: 720 });
  await expect
    .poll(() => title.evaluate((element) => element.scrollWidth - element.clientWidth))
    .toBeLessThanOrEqual(0);
  if (original) await page.setViewportSize(original);
}

/** AC-R2: no demo data, charts, tables, or placeholder numbers in the page content. */
async function expectNoDemoContent(page: Page): Promise<void> {
  const main = page.getByRole("main");
  await expect(main.locator("table, canvas, [role='grid']")).toHaveCount(0);
  expect((await main.textContent()) ?? "").not.toMatch(/\d/);
}

async function blurAndScreenshot(page: Page, name: string, project: string, outputPath: (name: string) => string) {
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await page.screenshot({ path: outputPath(`${name}-${project}.png`), fullPage: true });
}

test.describe("Workspace and settings routes", () => {
  for (const route of ALL_ROUTES) {
    test(`${route.path} renders its route shell by direct URL`, async ({ app, page }, testInfo) => {
      await app.open(route.path);
      await expect(page).toHaveURL(route.path);

      await expectRouteShell(app, route);
      await expectNoDemoContent(page);
      await app.expectGlobalCriteria(route.headingKey, { apiRequests: listRequests(app.monitor) });
      await blurAndScreenshot(page, route.key, testInfo.project.name, (name) => testInfo.outputPath(name));
    });
  }

  test("the sidebar links open every route", async ({ app, page }) => {
    await app.open("/");
    await expect(page.getByTestId("page-overview")).toBeVisible();

    for (const route of WORKSPACE_ROUTES) {
      await page.getByTestId(route.sidebarNav).click();
      await expect(page).toHaveURL(route.path);
      await expectRouteShell(app, route);
      await expectNoDemoContent(page);
      await app.expectGlobalCriteria(route.headingKey, { apiRequests: listRequests(app.monitor) });
    }

    // The Settings link lands on the first settings page.
    await page.getByTestId("nav-settings").click();
    await expect(page).toHaveURL("/settings/team");
    await expectTeamPage(app);
    await app.expectGlobalCriteria("nav.settingsTeam", {
      apiRequests: [...teamUrls(app), ...listRequests(app.monitor)],
    });
  });

  test("/settings redirects to Team, and the sub-nav switches between the settings pages", async ({ app, page }) => {
    await app.open("/settings");
    await expect(page).toHaveURL("/settings/team");
    await expectTeamPage(app);

    const subnav = page.getByTestId("settings-subnav");
    await expect(subnav).toHaveAccessibleName(app.t("settings.navLabel"));
    await expect(subnav.getByRole("link")).toHaveText(SETTINGS_PAGES.map(({ labelKey }) => app.t(labelKey)));
    await expect(page.getByTestId("nav-settings-team")).toHaveAttribute("aria-current", "page");
    await expect(page.getByTestId("nav-settings-roles")).not.toHaveAttribute("aria-current", "page");

    await page.getByTestId("nav-settings-roles").click();
    await expect(page).toHaveURL("/settings/roles");
    await expect(page.getByTestId("page-settings-roles")).toBeVisible();
    await expect(page.getByTestId("nav-settings-roles")).toHaveAttribute("aria-current", "page");
    await expect(page.getByTestId("nav-settings-team")).not.toHaveAttribute("aria-current", "page");
    await expect(page.getByTestId("nav-settings")).toHaveAttribute("aria-current", "page");

    // Keyboard only: the sub-nav links take a --ring focus ring, and Enter navigates.
    await page.keyboard.press("Shift+Tab");
    await expect(page.getByTestId("nav-settings-business-units")).toBeFocused();
    await page.keyboard.press("Shift+Tab");
    await expect(page.getByTestId("nav-settings-team")).toBeFocused();
    await expect.poll(() => focusRingUsesRingToken(page)).toBe(true);
    await page.keyboard.press("Enter");
    await expect(page).toHaveURL("/settings/team");
    await app.expectGlobalCriteria("nav.settingsTeam", { apiRequests: [rolesUrl(app), ...teamUrls(app)] });
  });

  test("/interviews says no scorecard is waiting, with no date", async ({ app, page }) => {
    await app.open("/interviews");
    const emptyState = page.getByTestId("empty-state");
    await expect(emptyState.getByRole("heading")).toHaveText(app.t("interviews.empty.title"));
    await expect(emptyState).toContainText(app.t("interviews.empty.description"));
    expect((await emptyState.textContent()) ?? "").not.toMatch(/\d/);
  });
});

test.describe("Command palette", () => {
  test("opens with the shortcut, filters in the active locale, and Enter navigates", async ({
    app,
    page,
  }, testInfo) => {
    await app.open("/jobs");
    await expect(page.getByTestId("page-jobs")).toBeVisible();

    await page.keyboard.press("ControlOrMeta+k");
    const palette = page.getByTestId("command-palette");
    await expect(palette).toBeVisible();
    await expect(palette).toHaveAccessibleName(app.t("shell.commandPalette.title"));
    const input = page.getByTestId("command-palette-input");
    await expect(input).toBeFocused();
    await expect(input).toHaveAttribute("placeholder", app.t("shell.commandPalette.placeholder"));
    await expect(input).toHaveAccessibleName(app.t("shell.commandPalette.title"));

    // Every route is listed before filtering.
    const items = palette.locator('[data-testid^="command-item-"]');
    // Overview, the other workspace routes, Analytics (covered by `analytics-dashboards.spec.ts`),
    // Offers (covered by `offers.spec.ts`), Referrals (covered by `referrals-contract-ui.spec.ts`),
    // Talent pool (covered by `talent-pool-search.spec.ts`), and every settings page.
    await expect(items).toHaveCount(WORKSPACE_ROUTES.length + 5 + SETTINGS_PAGES.length);
    await app.expectGlobalCriteria("nav.jobs", { apiRequests: listRequests(app.monitor) });
    await page.screenshot({ path: testInfo.outputPath(`command-palette-${testInfo.project.name}.png`) });

    // Part of the route name in the active locale narrows the list to that route.
    const label = app.t("nav.candidates");
    await input.fill(label.slice(0, 6).toLocaleLowerCase(app.locale));
    await expect(page.getByTestId("command-item-nav-candidates")).toBeVisible();
    await expect(page.getByTestId("command-item-nav-candidates")).toHaveAttribute("data-selected", "true");
    await expect(page.getByTestId("command-item-nav-jobs")).toHaveCount(0);

    // A route name in the other locale matches nothing: the list filters on translated labels only.
    const otherLocale: AppLocale = app.locale === "en-US" ? "pt-BR" : "en-US";
    await input.fill(translate(otherLocale, "nav.jobs"));
    await expect(page.getByTestId("command-palette-empty")).toBeVisible();
    await expect(items).toHaveCount(0);
    await input.fill(label.slice(0, 6).toLocaleLowerCase(app.locale));
    await expect(page.getByTestId("command-item-nav-candidates")).toHaveAttribute("data-selected", "true");

    await page.keyboard.press("Enter");
    await expect(palette).toBeHidden();
    await expect(page).toHaveURL("/candidates");
    await expect(page.getByTestId("page-candidates")).toBeVisible();

    // The settings group name finds the settings sub-pages too.
    await page.keyboard.press("ControlOrMeta+k");
    await expect(palette).toBeVisible();
    await input.fill(app.t("nav.settings"));
    for (const { testId } of SETTINGS_PAGES) {
      await expect(page.getByTestId(`command-item-${testId}`)).toBeVisible();
    }
    await page.keyboard.press("ArrowDown");
    await expect(page.getByTestId("command-item-nav-settings-business-units")).toHaveAttribute("data-selected", "true");
    await page.keyboard.press("ArrowDown");
    await expect(page.getByTestId("command-item-nav-settings-roles")).toHaveAttribute("data-selected", "true");
    await page.keyboard.press("Enter");
    await expect(palette).toBeHidden();
    await expect(page).toHaveURL("/settings/roles");
    await expect(page.getByTestId("page-settings-roles")).toBeVisible();

    // A query that matches nothing shows the translated empty message.
    await page.getByTestId("command-palette-trigger").click();
    await expect(palette).toBeVisible();
    await input.fill("zzqxj");
    await expect(page.getByTestId("command-palette-empty")).toHaveText(app.t("shell.commandPalette.empty"));
    await expect(items).toHaveCount(0);
    await app.expectGlobalCriteria("nav.settingsRoles", {
      apiRequests: [rolesUrl(app), ...listRequests(app.monitor)],
    });
  });

  test("Esc closes the palette and returns focus to the element that had it", async ({ app, page }) => {
    await app.open("/pipeline");
    const link = page.getByTestId("nav-interviews");
    await link.focus();
    await expect(link).toBeFocused();

    await page.keyboard.press("ControlOrMeta+k");
    const palette = page.getByTestId("command-palette");
    await expect(palette).toBeVisible();
    await expect(page.getByTestId("command-palette-input")).toBeFocused();

    await page.keyboard.press("Escape");
    await expect(palette).toBeHidden();
    await expect(link).toBeFocused();
    await expect(page).toHaveURL("/pipeline");

    // The header trigger opens it from the keyboard as well, and focus returns to the trigger.
    const trigger = page.getByTestId("command-palette-trigger");
    await trigger.focus();
    await expect.poll(() => focusRingUsesRingToken(page)).toBe(true);
    await page.keyboard.press("Enter");
    await expect(palette).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(palette).toBeHidden();
    await expect(trigger).toBeFocused();
    expect(app.monitor.consoleErrors).toEqual([]);
    expect(app.monitor.pageErrors).toEqual([]);
  });
});
