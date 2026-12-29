import { expect, type Page, test } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import type { AppOptions } from "./support/app-test";
import { findContrastFailures, PageMonitor } from "./support/audits";
import { careerSiteFixtureIds as ids, useCareerSiteFixture } from "./support/career-site";
import { fastApplyFixture } from "./support/fast-apply";
import { translate } from "./support/locale-bundles";
import { loseAnswer } from "./support/lost-answer";
import { actOffline } from "./support/offline";

const scenario = test.extend<AppOptions>({
  appLocale: ["en-US", { option: true }],
  appTheme: ["light", { option: true }],
});

const publicPath = `/careers/${ids.organizationSlug}/${ids.careerSiteSlug}`;
const board = "career-block-open_roles_board";

async function prepare(page: Page, locale: string, theme: string, manage = true, organization: string[] = []) {
  const me: components["schemas"]["Me"] = {
    edition: "community",
    enterprise_modules: [],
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
      organization: ["organization.read", ...organization],
      business_units: { [ids.businessUnit]: manage ? ["jobs.read", "career_site.manage"] : ["jobs.read"] },
    },
    user: { id: ids.author, org_role: "owner", display_name: "Example Recruiter", email: "recruiter@example.test" },
  };
  await page.addInitScript(
    ({ locale, theme }) => {
      localStorage.setItem("veytor.locale", locale);
      localStorage.setItem("veytor.theme", theme);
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

const unitSite = `/v1/business-units/${ids.businessUnit}/career-site`;

/** Another recruiter saves a manual edit of the latest revision, and optionally publishes it. */
async function saveElsewhere(page: Page, publish = false) {
  await page.evaluate(
    async ({ base, publish }) => {
      const send = async (path: string, body?: unknown) =>
        (await fetch(`${base}${path}`, body ? { method: "POST", body: JSON.stringify(body) } : undefined)).json();
      const settings = await send("");
      const latest = await send(`/revisions/${settings.latest_revision_id}`);
      const saved = await send("/revisions", {
        language: latest.language,
        document: latest.document,
        parent_revision_id: latest.id,
      });
      if (publish)
        await send(`/revisions/${saved.id}/publish`, {
          expected_published_revision_id: settings.published_revision_id,
        });
    },
    { base: unitSite, publish },
  );
}

/** The window regains focus after the cached data went stale, so React Query refetches it. */
async function returnToTab(page: Page) {
  await page.clock.fastForward(31_000);
  await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
}

scenario("edits and removes a talent pool section that is already there", async ({ page, appLocale, appTheme }) => {
  await prepare(page, appLocale, appTheme);
  await page.goto("/settings/career-site");
  await page.getByTestId("career-prompt").fill("Create our career site.");
  await page.getByTestId("career-generate").click();
  await expect(page.getByTestId("career-block-hero")).toBeVisible();
  // Nothing in the builder adds this section, so the revision that holds it comes from elsewhere.
  await page.evaluate(async (base) => {
    const send = async (path: string, body?: unknown) =>
      (await fetch(`${base}${path}`, body ? { method: "POST", body: JSON.stringify(body) } : undefined)).json();
    const latest = await send(`/revisions/${(await send("")).latest_revision_id}`);
    const pool = { type: "talent_pool_cta", headline: "Old headline", description: "Old text", button_label: "Old" };
    await send("/revisions", {
      language: latest.language,
      document: { ...latest.document, blocks: [...latest.document.blocks, pool] },
      parent_revision_id: latest.id,
    });
  }, unitSite);
  await page.reload();

  const saved = async () => {
    const request = page.waitForRequest(
      (sent) => sent.method() === "POST" && sent.url().endsWith(`${unitSite}/revisions`),
    );
    await page.getByTestId("career-save").click();
    const { document }: components["schemas"]["SaveCareerSiteRevision"] = (await request).postDataJSON();
    await expect(page.getByTestId("career-unsaved")).toHaveCount(0);
    return document.blocks.filter((block) => block.type === "talent_pool_cta");
  };

  await page.getByTestId("career-edit-document").click();
  const pool = page.getByTestId("career-edit-talent_pool_cta");
  await pool.locator("summary").click();
  for (const [field, text, limit] of [
    ["headline", "Stay in touch", "120"],
    ["description", "Send us your resume.", "300"],
    ["button", "Send resume", "40"],
  ] as const) {
    const input = pool.getByLabel(translate(appLocale, `jobs.careerSite.fields.${field}`), { exact: true });
    await expect(input).toHaveAttribute("maxlength", limit);
    await expect(input).toHaveAttribute("required", "");
    await input.fill(text);
  }
  expect(await saved()).toMatchObject([
    { headline: "Stay in touch", description: "Send us your resume.", button_label: "Send resume" },
  ]);

  await page.getByTestId("career-edit-document").click();
  await page.getByTestId("career-remove-talent_pool_cta").click();
  await expect(pool).toHaveCount(0);
  await expect(page.getByTestId("career-add-talent_pool_cta")).toHaveCount(0);
  expect(await saved()).toEqual([]);
});

async function generateAndEdit(page: Page, locale: AppOptions["appLocale"]) {
  await page.getByTestId("career-prompt").fill("Create our career site.");
  await page.getByTestId("career-generate").click();
  await expect(page.getByTestId("career-block-hero")).toBeVisible();
  await page.getByTestId("career-edit-document").click();
  const hero = page.getByTestId("career-edit-hero");
  await hero.locator("summary").click();
  const headline = hero.getByLabel(translate(locale, "jobs.careerSite.fields.headline"), { exact: true });
  await headline.fill("My unsaved headline");
  return headline;
}

scenario(
  "names the published revision, and no person, when another publish wins",
  async ({ page, appLocale, appTheme }) => {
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
    await page.getByTestId("career-publish").click();
    await saveElsewhere(page, true);
    await page.getByTestId("career-confirm-publish").click();
    const conflict = page.getByTestId("career-conflict");
    await expect(conflict).toContainText(translate(appLocale, "jobs.careerSite.conflicts.published"));
    const revision = page.getByTestId("career-conflict-revision");
    await expect(revision).toContainText(translate(appLocale, "jobs.careerSite.manual"));
    await expect(revision).toContainText("2026");
    await expect(page.getByTestId("career-site-builder")).not.toContainText(ids.author);
    await expect(page.getByTestId("career-confirm-publish")).toHaveCount(0);
  },
);

scenario("reads the history again after a lost answer, and keeps the edits", async ({ page, appLocale, appTheme }) => {
  await prepare(page, appLocale, appTheme);
  await page.goto("/settings/career-site");
  const headline = await generateAndEdit(page, appLocale);
  const error = page.getByTestId("career-error");
  const revisions = page.getByTestId(/^career-revision-[a-f0-9-]+$/);
  const save = () => page.getByTestId("career-save").click();
  const unconfirmed = translate(appLocale, "jobs.careerSite.unconfirmed");
  await actOffline(page, save, error, translate(appLocale, "errors.notSent"));
  await expect(revisions).toHaveCount(1);

  // The revision is stored, and the answer never arrives.
  let stored = false;
  await page.route(`**${unitSite}/revisions`, async (route) => {
    if (stored || route.request().method() !== "POST") return route.fallback();
    stored = true;
    await saveElsewhere(page);
    await route.abort();
  });
  await save();
  await expect(error).toHaveText(unconfirmed);
  await expect(revisions).toHaveCount(2);
  await expect(headline).toHaveValue("My unsaved headline");

  await page.getByTestId("career-discard").click();
  // Another kind of write, started offline, was never sent: the lost save says nothing about it.
  await page.getByTestId("career-publish").click();
  await page.getByTestId("career-slug").fill(ids.careerSiteSlug);
  await actOffline(
    page,
    () => page.getByTestId("career-confirm-publish").click(),
    page.getByTestId("career-publish-error"),
    translate(appLocale, "errors.notSent"),
  );
  await page.keyboard.press("Escape");
  await page.getByTestId("career-prompt").fill("Refine it");
  await loseAnswer(page, {
    url: `**${unitSite}/revisions/generate`,
    method: "POST",
    act: () => page.getByTestId("career-generate").click(),
    message: error,
    text: unconfirmed,
  });
  await expect(page.getByTestId("career-prompt")).toHaveValue("Refine it");

  await page.getByTestId("career-publish").click();
  await page.getByTestId("career-slug").fill(ids.careerSiteSlug);
  await loseAnswer(page, {
    url: `**${unitSite}/revisions/*/publish`,
    method: "POST",
    act: () => page.getByTestId("career-confirm-publish").click(),
    message: page.getByTestId("career-publish-error"),
    text: unconfirmed,
  });
});

scenario("keeps unsaved edits when a newer revision arrives", async ({ page, appLocale, appTheme }) => {
  await page.clock.install();
  await prepare(page, appLocale, appTheme);
  await page.goto("/settings/career-site");
  const headline = await generateAndEdit(page, appLocale);
  await saveElsewhere(page);
  await returnToTab(page);
  await expect(page.getByTestId("career-outdated")).toHaveText(translate(appLocale, "jobs.careerSite.outdated"));
  await expect(headline).toHaveValue("My unsaved headline");
  await expect(page.getByTestId("career-publish")).toBeDisabled();
  await page.getByTestId("career-prompt").fill("Refine it");
  await expect(page.getByTestId("career-generate")).toBeDisabled();
  await page.getByTestId("career-save").click();
  await expect(page.getByTestId("career-block-hero")).toContainText("My unsaved headline");
  await expect(page.getByTestId("career-outdated")).toHaveCount(0);
  await expect(page.getByTestId("career-publish")).toBeEnabled();
});

scenario("loads the newer revision after the edits are discarded", async ({ page, appLocale, appTheme }) => {
  await page.clock.install();
  await prepare(page, appLocale, appTheme);
  await page.goto("/settings/career-site");
  await generateAndEdit(page, appLocale);
  await saveElsewhere(page);
  await returnToTab(page);
  await page.getByTestId("career-discard").click();
  await expect(page.getByTestId("career-outdated")).toHaveCount(0);
  await expect(page.getByTestId("career-publish")).toBeEnabled();
  await expect(page.getByTestId(/^career-revision-[a-f0-9-]+$/)).toHaveCount(2);
});

scenario("keeps the builder when a background refetch fails", async ({ page, appLocale, appTheme }) => {
  await page.clock.install();
  await prepare(page, appLocale, appTheme);
  await page.goto("/settings/career-site");
  const headline = await generateAndEdit(page, appLocale);
  await page.getByTestId("career-prompt").fill("A request not sent yet");
  await page.route(`**${unitSite}`, (route) => route.abort());
  const failed = page.waitForEvent("requestfailed", (request) => request.url().endsWith(unitSite));
  await returnToTab(page);
  await failed;
  // Run the two query retries, so the query is in its error state.
  const retried = page.waitForEvent("requestfailed", (request) => request.url().endsWith(unitSite));
  await page.clock.fastForward(2_000);
  await retried;
  const last = page.waitForEvent("requestfailed", (request) => request.url().endsWith(unitSite));
  await page.clock.fastForward(4_000);
  await last;
  await expect(page.getByTestId("career-site-error")).toHaveCount(0);
  await expect(headline).toHaveValue("My unsaved headline");
  await expect(page.getByTestId("career-prompt")).toHaveValue("A request not sent yet");
});

for (const mode of ["light", "dark"] as const) {
  for (const status of [404, 500]) {
    scenario(
      `a ${mode} site reads well in the other app theme when jobs return ${status}`,
      async ({ page, appLocale }) => {
        await prepare(page, appLocale, mode === "light" ? "dark" : "light");
        await useCareerSiteFixture(page, { published: true, themeMode: mode });
        await page.route("**/v1/public/organizations/*/jobs?*", (route) =>
          route.fulfill({ status, contentType: "application/problem+json", json: { title: "failed", status } }),
        );
        await page.goto(publicPath);
        await expect(page.getByTestId(status === 404 ? "careers-not-found" : "careers-error")).toBeVisible();
        expect(await findContrastFailures(page, "[data-testid=career-site-renderer]")).toEqual([]);
      },
    );
  }
}

scenario("shows a translated not-found page for an unpublished site", async ({ page, appLocale, appTheme }) => {
  await prepare(page, appLocale, appTheme);
  await page.goto(publicPath);
  await expect(page.getByTestId("careers-not-found")).toHaveText(translate(appLocale, "jobs.careers.notFoundTitle"));
  await expect(page.getByTestId("career-site-renderer")).toHaveCount(0);
});

const generatePath = `**${unitSite}/revisions/generate`;

function problem(status: number, code: string, headers: Record<string, string> = {}) {
  return {
    status,
    headers,
    contentType: "application/problem+json",
    json: { type: `urn:talvoro:problem:${code}`, title: code, status },
  };
}

scenario("says why the site could not be generated", async ({ page, appLocale, appTheme }, testInfo) => {
  await prepare(page, appLocale, appTheme);
  await page.goto("/settings/career-site");
  await page.getByTestId("career-prompt").fill("Create our career site.");
  const causes = [
    [problem(409, "ai-not-configured"), "jobs.architect.errors.notConfigured"],
    [problem(429, "rate-limited"), "jobs.architect.errors.rateLimited"],
    [problem(429, "budget-exhausted"), "jobs.architect.errors.budgetExhausted"],
    [problem(502, "upstream-failed"), "jobs.architect.errors.upstream"],
    [problem(422, "validation-failed"), "jobs.careerSite.writeFailed"],
  ] as const;
  for (const [response, key] of causes) {
    await page.route(generatePath, (route) => route.fulfill(response), { times: 1 });
    await page.getByTestId("career-generate").click();
    await expect(page.getByTestId("career-error")).toContainText(translate(appLocale, key));
  }
  await page.route(generatePath, (route) => route.fulfill(problem(429, "rate-limited", { "retry-after": "30" })), {
    times: 1,
  });
  await page.getByTestId("career-generate").click();
  await expect(page.getByTestId("career-error")).toContainText("30");
  await page.screenshot({ path: testInfo.outputPath("generate-error.png") });
});

scenario("points at a required field left empty in a closed section", async ({ page, appLocale, appTheme }) => {
  await prepare(page, appLocale, appTheme);
  await page.goto("/settings/career-site");
  const headline = await generateAndEdit(page, appLocale);
  await headline.clear();
  const hero = page.getByTestId("career-edit-hero");
  await hero.locator("summary").click();
  await expect(headline).toBeHidden();
  await page.getByTestId("career-save").click();
  await expect(headline).toBeFocused();
});

scenario("drops the empty author role and keeps headings in the site font", async ({ page, appLocale, appTheme }) => {
  await prepare(page, appLocale, appTheme);
  await page.goto("/settings/career-site");
  await page.getByTestId("career-prompt").fill("Create our career site.");
  await page.getByTestId("career-generate").click();
  await page.getByTestId("career-edit-document").click();
  await page.getByTestId("career-font-pair").selectOption("system_serif");
  const team = page.getByTestId("career-edit-team_testimonials");
  await team.locator("summary").click();
  await team.getByLabel(translate(appLocale, "jobs.careerSite.fields.role"), { exact: true }).clear();
  await page.getByTestId("career-save").click();
  await expect(page.getByTestId("career-block-team_testimonials").locator("figcaption")).toHaveText("Jordan Lee");
  await page.getByTestId("career-publish").click();
  await page.getByTestId("career-slug").fill(ids.careerSiteSlug);
  await page.getByTestId("career-confirm-publish").click();
  await expect(page.getByTestId("career-public-link")).toBeVisible();
  await page.goto(publicPath);
  await expect(page.getByRole("link", { name: "Software Engineer" })).toBeVisible();
  const headings = page.getByTestId("career-site-renderer").locator("h3");
  await expect(headings).not.toHaveCount(0);
  for (const heading of await headings.all()) await expect(heading).toHaveCSS("font-family", "Georgia, serif");
});

scenario("shows the talent pool button in the preview without a link", async ({ page, appLocale, appTheme }) => {
  await prepare(page, appLocale, appTheme);
  await page.goto("/settings/career-site");
  await page.getByTestId("career-prompt").fill("Create our career site.");
  await page.getByTestId("career-generate").click();
  await expect(page.getByTestId(board)).toBeVisible();
  await page.evaluate(async (base) => {
    const read = async (path: string) => (await fetch(`${base}${path}`)).json();
    const latest = await read(`/revisions/${(await read("")).latest_revision_id}`);
    latest.document.blocks.push({
      type: "talent_pool_cta",
      headline: "Stay in touch",
      description: "",
      button_label: "Join",
    });
    await fetch(`${base}/revisions`, {
      method: "POST",
      body: JSON.stringify({ language: latest.language, document: latest.document, parent_revision_id: latest.id }),
    });
  }, unitSite);
  await page.reload();
  const button = page.getByTestId("career-preview-frame").getByTestId("career-talent-pool");
  await expect(button).toBeVisible();
  await expect(button).toHaveJSProperty("tagName", "SPAN");
});

scenario("keeps the public page while it refetches on focus", async ({ page, appLocale, appTheme }) => {
  await page.clock.install();
  await prepare(page, appLocale, appTheme);
  await useCareerSiteFixture(page, { published: true });
  await page.goto(publicPath);
  const role = page.getByRole("link", { name: "Software Engineer" });
  await expect(role).toBeVisible();
  const question = page.getByTestId("career-block-faq_accordion").locator("details");
  await question.locator("summary").click();
  // Hold both refetches, so the page is checked while they are in flight.
  let release = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route("**/v1/public/organizations/**", async (route) => {
    await held;
    await route.fallback();
  });
  const site = page.waitForRequest((request) => request.url().endsWith(`/career-sites/${ids.careerSiteSlug}`));
  const jobs = page.waitForRequest((request) => request.url().includes(`/${ids.organizationSlug}/jobs?`));
  await returnToTab(page);
  await Promise.all([site, jobs]);
  await expect(question).toHaveAttribute("open", "");
  await expect(role).toBeVisible();
  release();
});

const sitePath = `/career-sites/${ids.careerSiteSlug}`;
const jobsPath = `/${ids.organizationSlug}/jobs`;

/** Opens the published site under a fake clock, so a return to the tab finds stale data. */
async function openPublished(page: Page, locale: string, theme: string) {
  await page.clock.install();
  await prepare(page, locale, theme);
  // biome-ignore lint/correctness/useHookAtTopLevel: This is a Playwright HTTP fixture, not a React hook.
  await useCareerSiteFixture(page, { published: true });
  await page.goto(publicPath);
  await expect(page.getByRole("link", { name: "Software Engineer" })).toBeVisible();
}

/** Answers the public reads whose path ends in `path` with a problem. Returns the attempts so far. */
async function failReads(page: Page, path: string, status: number) {
  const attempts = { count: 0 };
  await page.route(
    ({ pathname }) => pathname.endsWith(path),
    (route) => {
      attempts.count += 1;
      return route.fulfill(problem(status, "failed"));
    },
  );
  return attempts;
}

scenario("keeps the loaded page when a refetch fails", async ({ page, appLocale, appTheme }, testInfo) => {
  await page.setViewportSize({ width: 390, height: 600 });
  await openPublished(page, appLocale, appTheme);
  const question = page.getByTestId("career-block-faq_accordion").locator("details");
  await question.locator("summary").click();
  const scrolled = await page.evaluate(() => window.scrollY);
  expect(scrolled).toBeGreaterThan(0);

  // Each read fails on its three attempts. The next refetch is held: a query keeps its error while
  // it is in flight, so the page is checked with both reads known to have failed.
  let release = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  const attempts = new Map([
    [sitePath, 0],
    [jobsPath, 0],
  ]);
  for (const path of attempts.keys()) {
    await page.route(
      ({ pathname }) => pathname.endsWith(path),
      async (route) => {
        const attempt = (attempts.get(path) ?? 0) + 1;
        attempts.set(path, attempt);
        if (attempt <= 3) return route.fulfill(problem(503, "service-unavailable"));
        await held;
        return route.fallback();
      },
    );
  }
  await expect(async () => {
    await returnToTab(page);
    expect(Math.min(...attempts.values())).toBeGreaterThan(3);
  }).toPass();
  await expect(page.getByRole("link", { name: "Software Engineer" })).toBeVisible();
  await expect(question).toHaveAttribute("open", "");
  expect(await page.evaluate(() => window.scrollY)).toBe(scrolled);
  await expect(page.getByTestId("careers-error")).toHaveCount(0);
  await expect(page.getByTestId("careers-loading")).toHaveCount(0);
  await page.screenshot({ path: testInfo.outputPath("refetch-failed.png") });
  release();
});

scenario("replaces the page when a refetch finds no site", async ({ page, appLocale, appTheme }) => {
  await openPublished(page, appLocale, appTheme);
  await failReads(page, sitePath, 404);
  await returnToTab(page);
  await expect(page.getByTestId("careers-not-found")).toBeVisible();
  await expect(page.getByTestId("career-site-renderer")).toHaveCount(0);

  // A later transient failure does not bring the withdrawn page back.
  await failReads(page, sitePath, 503);
  await returnToTab(page);
  await expect(page.getByTestId("careers-error")).toBeVisible();
  await expect(page.getByTestId("career-site-renderer")).toHaveCount(0);
});

scenario("replaces the jobs list when a refetch finds no jobs", async ({ page, appLocale, appTheme }) => {
  await openPublished(page, appLocale, appTheme);
  await failReads(page, jobsPath, 404);
  await returnToTab(page);
  await expect(page.getByTestId("careers-not-found")).toBeVisible();
  await expect(page.getByRole("link", { name: "Software Engineer" })).toHaveCount(0);
});

scenario("shows the load error when the first read fails", async ({ page, appLocale, appTheme }) => {
  await prepare(page, appLocale, appTheme);
  // biome-ignore lint/correctness/useHookAtTopLevel: This is a Playwright HTTP fixture, not a React hook.
  await useCareerSiteFixture(page, { published: true });
  const attempts = await failReads(page, sitePath, 503);
  await page.goto(publicPath);
  await expect(page.getByTestId("careers-error")).toBeVisible();
  await expect(page.getByTestId("career-site-renderer")).toHaveCount(0);
  expect(attempts.count).toBe(3);
});

const publishConflicts = [
  { rule: "needsSlug", slug: null },
  { rule: "slugFixed", slug: "earlier-address" },
] as const;

for (const { rule, slug } of publishConflicts) {
  scenario(`explains the ${rule} publish conflict`, async ({ page, appLocale, appTheme }) => {
    await prepare(page, appLocale, appTheme);
    await page.goto("/settings/career-site");
    await page.getByTestId("career-prompt").fill("Create our career site.");
    await page.getByTestId("career-generate").click();
    await page.getByTestId("career-publish").click();
    await page.getByTestId("career-slug").fill(ids.careerSiteSlug);
    // Nothing was published meanwhile, so the reloaded slug tells which rule refused the publish.
    await page.route(`**${unitSite}/revisions/*/publish`, async (route) => {
      await page.route(`**${unitSite}`, (read) =>
        read.fulfill({
          json: {
            career_site_slug: slug,
            public_url: null,
            published_revision_id: null,
            latest_revision_id: null,
            surfaces: {
              light: { surface: "#FFFFFF", body_text: "#151B24" },
              dark: { surface: "#151B24", body_text: "#FFFFFF" },
            },
          },
        }),
      );
      await route.fulfill(problem(409, "career-site-conflict"));
    });
    await page.getByTestId("career-confirm-publish").click();
    await expect(page.getByTestId("career-conflict")).toHaveText(
      translate(appLocale, `jobs.careerSite.conflicts.${rule}`),
    );
  });
}

scenario("says that another business unit has the address slug", async ({ page, appLocale, appTheme }, testInfo) => {
  await prepare(page, appLocale, appTheme);
  await page.goto("/settings/career-site");
  await page.getByTestId("career-prompt").fill("Create our career site.");
  await page.getByTestId("career-generate").click();
  await page.getByTestId("career-publish").click();
  await page.getByTestId("career-slug").fill("taken");
  await page.route(`**${unitSite}`, (route) =>
    route.request().method() === "PATCH" ? route.fulfill(problem(409, "conflict")) : route.fallback(),
  );
  await page.getByTestId("career-confirm-publish").click();
  await expect(page.getByTestId("career-publish-error")).toHaveText(translate(appLocale, "jobs.careerSite.slugTaken"));
  await expect(page.getByTestId("career-slug")).toHaveValue("taken");
  await page.screenshot({ path: testInfo.outputPath("slug-taken.png") });
});

const jobPagePath = `/careers/${ids.organizationSlug}/jobs/20000000-0000-4000-8000-000000000021`;

for (const mode of ["light", "dark"] as const) {
  scenario(
    `a job page takes the theme and header of its ${mode} site`,
    async ({ page, appLocale, baseURL }, testInfo) => {
      const monitor = new PageMonitor(page, new URL(baseURL ?? "").origin);
      // The app theme is the opposite one, so only the site can decide the look.
      await prepare(page, appLocale, mode === "light" ? "dark" : "light");
      await useCareerSiteFixture(page, { published: true, themeMode: mode });
      await page.goto(`${jobPagePath}?ref=abc&utm_source=board`);
      const site = page.getByTestId("career-site-renderer");
      await expect(site.locator("header")).toContainText("Northstar");
      await expect(site).toHaveCSS("color-scheme", mode);
      await expect(page.getByTestId("careers-job")).toBeVisible();
      await expect(page.getByTestId("theme-toggle")).toHaveCount(0);
      await expect(page.getByTestId("careers-apply")).toHaveAttribute("href", /apply\?ref=abc&utm_source=board$/);
      expect(await findContrastFailures(page, "[data-testid=career-site-renderer]")).toEqual([]);
      for (const width of [1440, 1024, 768, 390]) {
        await page.setViewportSize({ width, height: 900 });
        expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
        await page.screenshot({ path: testInfo.outputPath(`job-${mode}-${width}.png`) });
      }
      await page.getByTestId("careers-back").click();
      await expect(page).toHaveURL(new RegExp(`${publicPath}$`));
      expect(monitor.consoleErrors).toEqual([]);
    },
  );
}

scenario("a job page keeps the app's look without a published site", async ({ page, appLocale, appTheme }) => {
  await prepare(page, appLocale, appTheme);
  await page.goto(jobPagePath);
  await expect(page.getByTestId("careers-job")).toBeVisible();
  await expect(page.getByTestId("career-site-renderer")).toHaveCount(0);
  await expect(page.getByTestId("theme-toggle")).toBeVisible();
});

scenario(
  "shows and changes the confirmation email ceiling in the builder",
  async ({ page, appLocale, appTheme }, testInfo) => {
    await prepare(page, appLocale, appTheme, true, ["privacy.read", "privacy.manage"]);
    const fetchFastApply = fastApplyFixture();
    await page.route("**/v1/privacy/confirmation-emails", async (route) => {
      const request = route.request();
      const response = await fetchFastApply(
        new Request(request.url(), {
          method: request.method(),
          body: request.method() === "GET" ? undefined : request.postData(),
        }),
      );
      await route.fulfill({ status: response.status, contentType: "application/json", body: await response.text() });
    });
    await page.goto("/settings/career-site");
    await expect(page.getByTestId("confirmation-emails-sent")).toBeVisible();
    await page.getByTestId("confirmation-emails-ceiling").fill("2500");
    await loseAnswer(page, {
      url: "**/v1/privacy/confirmation-emails",
      method: "PUT",
      act: () => page.getByTestId("confirmation-emails-save").click(),
      message: page.getByTestId("confirmation-emails-save-error"),
      text: translate(appLocale, "errors.unconfirmed"),
    });
    await page.getByTestId("confirmation-emails-save").click();
    await expect(page.getByTestId("confirmation-emails-sent")).toContainText("2500");
    await page.getByTestId("confirmation-emails").scrollIntoViewIfNeeded();
    await page.screenshot({ path: testInfo.outputPath("ceiling-card.png") });
  },
);
