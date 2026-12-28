/**
 * The Overview with data: how many people are in each stage of the open jobs, each job's own journey,
 * and what waits for the signed-in user. The API answers are fixtures.
 */
import { expect, type Page, test } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import type { AppOptions } from "./support/app-test";
import { expectLocalizedStrings, findContrastFailures } from "./support/audits";
import { chooseLocale } from "./support/locale";
import { translate } from "./support/locale-bundles";
import { pipelineFixtureIds as ids, installPipelineFixture, pipelineFixture } from "./support/pipeline";

type Schema = components["schemas"];

const scenario = test.extend<AppOptions>({
  appLocale: ["en-US", { option: true }],
  appTheme: ["light", { option: true }],
});

const JOB_TITLE = "Example job";

/** Opens the Overview of a member with `permissions` in the one unit, over fixture answers. */
async function openOverview(page: Page, permissions: string[]) {
  const me: Schema["Me"] = {
    business_units: [
      {
        id: ids.businessUnit,
        name: "Engineering",
        archived: false,
        country_code: "US",
        currency_code: "USD",
        distance_unit: "mi",
        is_external_client: false,
      },
    ],
    organization: { id: ids.businessUnit, name: "Example", slug: "example" },
    edition: "community",
    enterprise_modules: [],
    permissions: {
      organization: ["organization.read"],
      business_units: { [ids.businessUnit]: permissions },
    },
    user: { id: ids.candidate, org_role: "member", display_name: "Example Manager", email: "manager@example.test" },
  };
  await page.route("**/v1/me", (route) => route.fulfill({ json: me }));
  await page.route("**/readyz", (route) => route.fulfill({ json: { status: "ready", checks: [] } }));
  await installPipelineFixture(page, pipelineFixture(3, 2));
  await page.route(`**/v1/business-units/${ids.businessUnit}/jobs?*`, (route) => {
    const open = new URL(route.request().url()).searchParams.get("status") === "open";
    const job = { id: ids.job, title: JOB_TITLE, headcount: { total: 3, filled: 1, cancelled: 0 } };
    return route.fulfill({ json: { items: open ? [job] : [job, { ...job, id: ids.offer }], next_cursor: null } });
  });

  await page.goto("/");
  await expect(page.getByTestId("page-overview")).toBeVisible();
}

const MANAGER = ["applications.read", "jobs.read", "jobs.approve"];

scenario("shows where people are, the open jobs, and what waits", async ({ page, appLocale }, testInfo) => {
  await openOverview(page, MANAGER);
  const overview = page.getByTestId("page-overview");
  if (appLocale !== "en-US") await chooseLocale(page, appLocale);

  await expect(overview.getByText("Example Manager")).toBeVisible();
  const counts = { applied: "3", screening: "2", interview: "0", offer: "0", hired: "0" };
  for (const [stage, count] of Object.entries(counts)) {
    const column = page.getByTestId(`overview-flow-${stage}`);
    await expect(column.locator("dt")).toHaveText(translate(appLocale, `pipeline.stages.${stage}`));
    await expect(column.locator("dd")).toHaveText(count);
  }

  const job = page.getByTestId(`overview-job-${ids.job}`);
  await expect(job).toContainText(JOB_TITLE);
  await expect(job).toContainText("5");
  await expect(job).toHaveAttribute("href", `/jobs/${ids.job}/pipeline`);

  const waiting = page.getByTestId("overview-attention-jobs");
  await expect(waiting).toContainText(translate(appLocale, "overview.attention.jobs"));
  await expect(waiting).toContainText("2");
  await expect(waiting).toHaveAttribute("href", "/jobs?status=pending_approval");

  await expectLocalizedStrings(page, appLocale);
  await expect.poll(() => findContrastFailures(page)).toEqual([]);
  await page.screenshot({
    path: testInfo.outputPath(`overview-data-${testInfo.project.name}.png`),
    fullPage: true,
    animations: "disabled",
  });

  await job.click();
  await expect(page.getByTestId("pipeline-board")).toBeVisible();
});

scenario("says what it could not read, and reads it again", async ({ page, appLocale }) => {
  let refused = true;
  const lists: string[] = [];
  page.on("request", (request) => lists.push(new URL(request.url()).pathname));
  await openOverview(page, MANAGER);
  if (appLocale !== "en-US") await chooseLocale(page, appLocale);
  await expect(page.getByTestId("overview-attention-jobs")).toBeVisible();
  // The lists this person may not open are not asked for.
  expect(lists.filter((path) => /privacy-requests|scorecard-requests|offer-approvals/.test(path))).toEqual([]);

  await page.route(/\/pipeline\?limit_per_stage=1$/, (route) =>
    refused ? route.fulfill({ status: 500, json: {} }) : route.fallback(),
  );
  await page.reload();
  const failed = page.getByTestId("overview-flow-error");
  await expect(failed).toContainText(translate(appLocale, "overview.flow.failed"), { timeout: 15_000 });
  refused = false;
  await page.getByTestId("overview-flow-retry").click();
  await expect(page.getByTestId("overview-flow-applied").locator("dd")).toHaveText("3");
});

/** The element holds more than it shows, and the wheel reaches its end. */
async function wheelReachesEnd(page: Page, testId: string) {
  const box = page.getByTestId(testId);
  await expect.poll(() => box.evaluate((element) => element.scrollHeight - element.clientHeight)).toBeGreaterThan(1);
  await box.hover();
  await page.mouse.wheel(0, 5_000);
  await expect
    .poll(() => box.evaluate((element) => element.scrollHeight - element.clientHeight - element.scrollTop))
    .toBeLessThanOrEqual(1);
}

scenario("keeps every page of the menu and every part of a drawer within reach", async ({ page, appLocale }) => {
  await openOverview(page, MANAGER);
  if (appLocale !== "en-US") await chooseLocale(page, appLocale);

  // A short window: the collapsed menu scrolls to its last page.
  await page.setViewportSize({ width: 1366, height: 240 });
  await page.getByTestId("sidebar-toggle").click();
  await expect(page.getByTestId("app-sidebar")).toHaveCSS("width", "88px");
  await wheelReachesEnd(page, "sidebar-content");
  await expect(page.getByTestId("sidebar-content").getByRole("link").last()).toBeInViewport({ ratio: 1 });

  // A narrow phone: the menu leaves a strip of the page to tap, and choosing a page closes it.
  await page.setViewportSize({ width: 320, height: 640 });
  await page.getByTestId("sidebar-toggle").click();
  const menu = page.locator('[data-mobile="true"]');
  await expect(menu).toBeInViewport({ ratio: 1 });
  // The layout width, in whole pixels: the box of a sliding menu can carry a fraction, as in 256.0000076.
  expect(await menu.evaluate((element: HTMLElement) => element.offsetWidth)).toBeLessThanOrEqual(256);
  await page.getByTestId("nav-pipeline").click();
  await expect(menu).toHaveCount(0);
  await page.goto("/");

  // The stages of the picture keep their whole names between a phone and a laptop.
  for (const width of [390, 768, 1024, 1280]) {
    await page.setViewportSize({ width, height: 800 });
    const names = page.getByTestId("overview-flow-stages").locator("dt > span:last-child");
    await expect(names).toHaveCount(5);
    const cut = await names.evaluateAll((all) => all.filter((name) => name.scrollWidth > name.clientWidth + 1).length);
    expect(cut, `stage names cut at ${width} px`).toBe(0);
  }

  // A drawer longer than the screen scrolls with the wheel.
  await page.setViewportSize({ width: 1366, height: 420 });
  await page.getByTestId(`overview-job-${ids.job}`).click();
  await page.getByTestId(`application-open-${ids.application}`).click();
  await expect(page.getByTestId("pipeline-application-sheet")).toBeVisible();
  await wheelReachesEnd(page, "pipeline-application-sheet");
});
