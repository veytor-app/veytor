import { expect, type Page, test } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import type { AppOptions } from "./support/app-test";
import { findContrastFailures } from "./support/audits";
import { careerSiteFixtureIds as ids, useCareerSiteFixture } from "./support/career-site";
import { translate } from "./support/locale-bundles";

const scenario = test.extend<AppOptions>({
  appLocale: ["en-US", { option: true }],
  appTheme: ["light", { option: true }],
});

const publicPath = `/careers/${ids.organizationSlug}/${ids.careerSiteSlug}`;
const board = "career-block-open_roles_board";

async function prepare(page: Page, locale: string, theme: string, manage = true) {
  const me: components["schemas"]["Me"] = {
    edition: "community",
    organization: { id: ids.businessUnit, name: "Northstar", slug: ids.organizationSlug },
    business_units: [
      {
        id: ids.businessUnit,
        name: "Product",
        archived: false,
        country_code: "US",
        currency_code: "USD",
        distance_unit: "mi",
        is_external_client: false,
      },
    ],
    permissions: {
      organization: ["organization.read"],
      business_units: { [ids.businessUnit]: manage ? ["jobs.read", "career_site.manage"] : ["jobs.read"] },
    },
    user: { id: ids.author, org_role: "owner", display_name: "Example Recruiter", email: "recruiter@example.test" },
  };
  await page.addInitScript(
    ({ locale, theme }) => {
      localStorage.setItem("talvoro.locale", locale);
      localStorage.setItem("talvoro.theme", theme);
    },
    { locale, theme },
  );
  await page.route("**/v1/me", (route) => route.fulfill({ json: me }));
  await page.route(`**/v1/business-units/${ids.businessUnit}`, (route) =>
    route.fulfill({ json: { ...me.business_units[0], branding_config: {}, created_at: "2026-01-01T00:00:00Z" } }),
  );
  await page.route("**/readyz", (route) => route.fulfill({ json: { status: "ready", checks: [] } }));
  await page.route(`**/v1/business-units/${ids.businessUnit}/jobs?*`, (route) =>
    route.fulfill({ json: { items: [], next_cursor: null } }),
  );
  // biome-ignore lint/correctness/useHookAtTopLevel: This is a Playwright HTTP fixture, not a React hook.
  await useCareerSiteFixture(page);
  await page.route("**/v1/countries", (route) => route.fulfill({ json: { countries: [] } }));
}

scenario(
  "generates, refines, publishes, filters and rolls back the contract-backed site",
  async ({ page, appLocale, appTheme }, testInfo) => {
    const errors: string[] = [];
    page.on("pageerror", (error) => errors.push(error.message));
    page.on("console", (message) => {
      if (message.type() === "error") errors.push(message.text());
    });
    await prepare(page, appLocale, appTheme);
    await page.goto("/settings");
    await expect(page.getByTestId("career-site-builder")).toBeVisible();
    await expect(page.getByTestId("nav-settings-career-site")).toBeVisible();
    await page.getByTestId("career-prompt").fill("Create a site for our product team");
    await page.getByTestId("career-generate").click();
    const blocks = page.getByTestId(/^career-block-/);
    await expect(blocks).toHaveCount(8);
    await expect(blocks.last()).toHaveAttribute("data-testid", board);
    const first = await page
      .getByTestId(/^career-revision-[a-f0-9-]+$/)
      .first()
      .getAttribute("data-testid");
    await page.getByTestId("career-publish").click();
    await page.getByTestId("career-slug").fill(ids.careerSiteSlug);
    await expect(page.getByTestId("career-publish-address")).toContainText(publicPath);
    await page.getByTestId("career-confirm-publish").click();
    await expect(page.getByTestId("career-public-link")).toBeVisible();
    await page.getByTestId("career-prompt").fill("Move open roles right below the hero");
    await page.getByTestId("career-generate").click();
    await expect(blocks.nth(1)).toHaveAttribute("data-testid", board);
    await expect(page.getByTestId("career-prompt-history")).toContainText("Move open roles right below the hero");
    await page.getByTestId("career-mobile").click();
    await expect(page.getByTestId("career-preview-frame")).toHaveCSS("width", "390px");
    await page.getByTestId("career-desktop").click();
    for (const width of [1440, 1024, 768, 390]) {
      await page.setViewportSize({ width, height: 900 });
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
      await page.screenshot({ path: testInfo.outputPath(`builder-${width}.png`) });
    }
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.getByTestId("career-edit-document").click();
    if (appTheme === "dark") await page.getByTestId("career-theme-mode").selectOption("dark");
    const requested = appTheme === "dark" ? "#000000" : "#FFFFFF";
    await page.getByTestId("career-brand-color").fill(requested);
    await expect(page.getByTestId("career-publish")).toBeDisabled();
    const heroEditor = page.getByTestId("career-edit-hero");
    await heroEditor.locator("summary").click();
    await heroEditor
      .getByLabel(translate(appLocale, "jobs.careerSite.fields.headline"), { exact: true })
      .fill("Build with our team");
    await page.getByTestId("career-down-stats_strip").click();

    await page.getByTestId("career-save").click();
    await expect(page.getByTestId("career-color-adjustment")).toContainText(
      translate(appLocale, "jobs.careerSite.adjusted"),
    );
    await expect(page.getByTestId("career-color-adjustment")).toContainText(requested);
    await expect(blocks.nth(2)).toHaveAttribute("data-testid", "career-block-culture_values");
    await expect(blocks.first()).toContainText("Build with our team");
    await page.getByTestId("career-publish").click();
    await expect(page.getByTestId("career-publish-address")).toContainText(publicPath);
    await page.getByTestId("career-confirm-publish").click();
    await expect(page.getByTestId("career-public-link")).toBeVisible();
    await expect(page.getByTestId("career-publish")).toBeDisabled();
    await page.goto(publicPath);
    await expect(blocks.nth(1)).toHaveAttribute("data-testid", board);
    await expect(page.getByTestId("career-site-renderer")).toHaveAttribute("lang", appLocale);
    await expect(page.locator("html")).toHaveAttribute("lang", appLocale);
    await expect(page.getByTestId("app-sidebar")).toHaveCount(0);
    await expect(page.getByRole("link", { name: "Product Designer" })).toBeVisible();
    await page.getByTestId("career-department").selectOption("Engineering");
    await expect(page.getByRole("link", { name: "Product Designer" })).toHaveCount(0);
    await expect(page.getByRole("link", { name: "Software Engineer" })).toBeVisible();
    await page.getByTestId("career-department").selectOption("");
    await page.getByTestId("career-country").selectOption("BR");
    await expect(page.getByRole("link", { name: "Software Engineer" })).toHaveCount(0);
    await expect(page.getByRole("link", { name: "Product Designer" })).toBeVisible();
    await page.getByTestId("career-country").selectOption("");
    await expect(page.getByRole("link", { name: "Software Engineer" })).toBeVisible();
    expect(await findContrastFailures(page, "[data-testid=career-site-renderer]")).toEqual([]);
    for (const width of [1440, 1024, 768, 390]) {
      await page.setViewportSize({ width, height: 900 });
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
      await page.screenshot({ path: testInfo.outputPath(`public-${width}.png`) });
    }
    await page.goto(`/careers/${ids.organizationSlug}`);
    await expect(page.getByTestId(`career-site-link-${ids.careerSiteSlug}`)).toBeVisible();
    await page.goto("/settings/career-site");
    if (!first) throw new Error("First revision is missing.");
    await expect(page.getByTestId(first.replace("career-revision-", "career-publish-"))).toHaveText(
      translate(appLocale, "jobs.careerSite.rollback"),
    );
    await page.getByTestId(first.replace("career-revision-", "career-publish-")).click();
    await page.getByTestId("career-confirm-publish").click();
    await expect(page.getByTestId(first)).toContainText(translate(appLocale, "jobs.careerSite.status.published"));
    await page.goto(publicPath);
    await expect(blocks.last()).toHaveAttribute("data-testid", board);
    expect(await findContrastFailures(page, "[data-testid=career-site-renderer]")).toEqual([]);
    expect(errors).toEqual([]);
  },
);

scenario("requires the career site permission", async ({ page, appLocale, appTheme }) => {
  await prepare(page, appLocale, appTheme, false);
  await page.goto("/settings/career-site");
  await expect(page.getByTestId("career-site-builder")).toHaveCount(0);
  await expect(page.getByTestId("nav-settings-career-site")).toHaveCount(0);
  await expect(page.getByTestId("forbidden-page")).toBeVisible();
});

scenario("reloads the current publication when a competing publish wins", async ({ page, appLocale, appTheme }) => {
  await prepare(page, appLocale, appTheme);
  await page.goto("/settings/career-site");
  await page.getByTestId("career-prompt").fill("Create our career site.");
  await page.getByTestId("career-generate").click();
  await expect(page.getByTestId("career-block-hero")).toBeVisible();
  await page.getByTestId("career-publish").click();
  await page.getByTestId("career-slug").fill(ids.careerSiteSlug);
  await page.getByTestId("career-confirm-publish").click();
  await expect(page.getByTestId("career-public-link")).toBeVisible();
  await page.getByTestId("career-prompt").fill("Move open roles right below the hero");
  await page.getByTestId("career-generate").click();
  await expect(page.getByTestId(/^career-block-/).nth(1)).toHaveAttribute("data-testid", board);
  await page.route(
    "**/career-site/revisions/*/publish",
    (route) =>
      route.fallback({
        postData: JSON.stringify({ expected_published_revision_id: null }),
      }),
    { times: 1 },
  );
  await page.getByTestId("career-publish").click();
  await page.getByTestId("career-confirm-publish").click();
  await expect(page.getByTestId("career-conflict")).toContainText(translate(appLocale, "jobs.careerSite.conflict"));
  await expect(page.getByTestId("career-conflict")).toContainText(ids.author);
  await expect(page.getByTestId("career-confirm-publish")).toHaveCount(0);
  await page.goto(publicPath);
  await expect(page.getByTestId(/^career-block-/).last()).toHaveAttribute("data-testid", board);
});

scenario("shows a translated not-found page for an unpublished site", async ({ page, appLocale, appTheme }) => {
  await prepare(page, appLocale, appTheme);
  await page.goto(publicPath);
  await expect(page.getByTestId("careers-not-found")).toHaveText(translate(appLocale, "jobs.careers.notFoundTitle"));
  await expect(page.getByTestId("career-site-renderer")).toHaveCount(0);
});
