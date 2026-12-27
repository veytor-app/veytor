/**
 * The Overview with data: how many people are in each stage of the open jobs, each job's own journey,
 * and what waits for the signed-in user. The API answers are fixtures.
 */
import { expect, test } from "@playwright/test";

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

scenario("shows where people are, the open jobs, and what waits", async ({ page, appLocale }, testInfo) => {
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
      business_units: { [ids.businessUnit]: ["applications.read", "jobs.read", "jobs.approve"] },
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
  const overview = page.getByTestId("page-overview");
  await expect(overview).toBeVisible();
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
  await page.screenshot({ path: testInfo.outputPath(`overview-data-${testInfo.project.name}.png`), fullPage: true });

  await job.click();
  await expect(page.getByTestId("pipeline-board")).toBeVisible();
});
