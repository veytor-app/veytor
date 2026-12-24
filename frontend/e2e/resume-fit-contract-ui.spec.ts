// The fit on board cards and in the application drawer, against the typed fixtures.

import { expect, type Page, test } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import type { AppOptions } from "./support/app-test";
import { chooseLocale } from "./support/locale";
import { translate } from "./support/locale-bundles";
import { pipelineFixtureIds as ids, installPipelineFixture, pipelineFixture } from "./support/pipeline";
import { fitEvaluationFixture, resumeMatchingFixtureIds } from "./support/resume-matching";

type Schema = components["schemas"];

const scenario = test.extend<AppOptions>({
  appLocale: ["en-US", { option: true }],
  appTheme: ["light", { option: true }],
});

const scored: Schema["FitSummary"] = { status: "scored", score: "4.0", score_100: 80, tier: "high", reason: null };
const evaluation: Schema["FitEvaluation"] = {
  ...fitEvaluationFixture,
  distance: { value: 12.4, unit: "mi", source: "candidate" },
};

/** The pipeline fixture, with a score on the first application only. */
function scoredPipeline() {
  const fetchPipeline = pipelineFixture(2);
  return async (request: Request) => {
    const response = await fetchPipeline(request);
    if (!response.headers.get("content-type")?.includes("json")) return response;
    const body: unknown = JSON.parse(await response.text(), (_, value) =>
      value && typeof value === "object" && value.id === ids.application && "fit" in value
        ? { ...value, fit: scored }
        : value,
    );
    return Response.json(body, { status: response.status, headers: response.headers });
  };
}

async function openBoard(page: Page) {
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
      business_units: { [ids.businessUnit]: ["applications.read", "applications.manage", "jobs.read"] },
    },
    user: { id: ids.candidate, org_role: "owner", display_name: "Example Recruiter", email: "recruiter@example.test" },
  };
  await page.route("**/v1/me", (route) => route.fulfill({ json: me }));
  await page.route("**/readyz", (route) => route.fulfill({ json: { status: "ready", checks: [] } }));
  await installPipelineFixture(page, scoredPipeline());
  // Registered last, so these answer before the pipeline fixture's empty fit.
  await page.route(
    (url) => url.pathname.endsWith(`/applications/${ids.application}/fit`),
    (route) => route.fulfill({ json: evaluation }),
  );
  await page.goto(`/jobs/${ids.job}/pipeline`);
  await expect(page.getByTestId("pipeline-board")).toBeVisible();
}

scenario("shows the fit on cards and its breakdown in the drawer", async ({ page, appLocale }, testInfo) => {
  await openBoard(page);
  if (appLocale !== "en-US") {
    await chooseLocale(page, appLocale);
    await expect(page.locator("html")).toHaveAttribute("lang", appLocale);
  }
  const score = page.getByTestId(`pipeline-fit-${ids.application}`);
  await expect(score).toHaveAttribute("data-tier", "high");
  await expect(score).toContainText(appLocale === "pt-BR" ? "4,0" : "4.0");
  await expect(page.getByTestId(`pipeline-fit-consent-${ids.application}`)).toContainText(
    translate(appLocale, "privacy.consents.status.active"),
  );
  const unscored = page.getByTestId(/^pipeline-fit-.*-reason$/);
  await expect(unscored).toHaveText(translate(appLocale, "jobs.matching.reasons.no_consent"));
  await page.screenshot({ path: testInfo.outputPath("fit-board.png"), animations: "disabled" });

  await page.getByTestId(`application-open-${ids.application}`).click();
  await expect(page.getByTestId("application-fit-score")).toHaveAttribute("data-tier", "high");
  await expect(page.getByTestId("application-fit-consent")).toHaveAttribute("data-status", "active");
  await expect(page.getByTestId("application-fit-overall_skill")).toBeVisible();
  // The job has no seniority level, so that component is not used.
  await expect(page.getByTestId("application-fit-seniority")).toContainText(
    translate(appLocale, "jobs.matching.breakdown.unused"),
  );
  await expect(page.getByTestId(`application-fit-criterion-${resumeMatchingFixtureIds.criterion}`)).toContainText(
    "Rust",
  );
  await expect(page.getByTestId("application-fit-distance")).toContainText(appLocale === "pt-BR" ? "12,4" : "12.4");
  await page.screenshot({ path: testInfo.outputPath("fit-drawer.png"), animations: "disabled" });

  for (const width of [1024, 768, 390]) {
    await page.setViewportSize({ width, height: 900 });
    await expect(page.getByTestId("application-fit")).toBeVisible();
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
    await page.screenshot({ path: testInfo.outputPath(`fit-drawer-${width}.png`), animations: "disabled" });
  }
});
