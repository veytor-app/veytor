import { expect, type Page, test } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import type { AppOptions } from "./support/app-test";
import { expectLocalizedStrings, PageMonitor } from "./support/audits";
import { careerSiteFixture, careerSiteFixtureIds, useCareerSiteFixture } from "./support/career-site";
import { chooseLocale } from "./support/locale";
import { translate } from "./support/locale-bundles";
import { loseAnswer } from "./support/lost-answer";
import { referralFixtureIds as ids, type ReferralFixtureOptions, useReferralFixture } from "./support/referrals";

type Schema = components["schemas"];

const scenario = test.extend<AppOptions>({
  appLocale: ["en-US", { option: true }],
  appTheme: ["light", { option: true }],
});

async function switchLocale(page: Page, locale: AppOptions["appLocale"]) {
  if (locale === "en-US") return;
  await chooseLocale(page, locale);
  await expect(page.locator("html")).toHaveAttribute("lang", locale);
}

async function signIn(page: Page, options?: ReferralFixtureOptions) {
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
    organization: { id: ids.businessUnit, name: "Northstar", slug: ids.organizationSlug },
    edition: "community",
    enterprise_modules: [],
    permissions: {
      organization: ["organization.read"],
      business_units: { [ids.businessUnit]: ["jobs.read", "referrals.create"] },
    },
    user: { id: ids.openLink, org_role: "member", display_name: "Example Employee", email: "e@example.test" },
  };
  await page.route("**/v1/me", (route) => route.fulfill({ json: me }));
  await page.route("**/readyz", (route) => route.fulfill({ json: { status: "ready", checks: [] } }));
  // biome-ignore lint/correctness/useHookAtTopLevel: This is a Playwright HTTP fixture, not a React hook.
  await useReferralFixture(page, options);
}

const openJob: Schema["JobBody"] = {
  id: ids.openJob,
  business_unit_id: ids.businessUnit,
  title: "Product Designer",
  status: "open",
  language: "en-US",
  autopilot_mode: "off",
  compliance: { blocking: false, findings: [], rules_version: "1" },
  created_at: "2026-01-01T09:00:00Z",
  updated_at: "2026-01-01T09:00:00Z",
  opened_at: "2026-01-01T09:00:00Z",
  created_by: { id: ids.openLink, kind: "user" },
  description: "Design hiring software.",
  headcount: { total: 1, open: 1, filled: 0, cancelled: 0 },
  knockout_questions: [],
  location: { country_code: "US", city: "Denver" },
  openings: [],
  requirements_json: { criteria: [] },
  scorecard_template: { attributes: [] },
  workplace_type: "remote",
  valid_through: null,
  ideal_disc_vector: null,
};

scenario("lists the caller's links and copies one", async ({ page, context, appLocale, baseURL }, testInfo) => {
  const origin = new URL(baseURL ?? "").origin;
  const monitor = new PageMonitor(page, origin);
  await context.grantPermissions(["clipboard-read", "clipboard-write"], { origin });
  await signIn(page, { linked: true });
  await page.goto("/referrals");
  await expect(page.getByTestId("referrals-table")).toBeVisible();
  await switchLocale(page, appLocale);
  await expect(page.getByTestId("nav-referrals")).toHaveAttribute("aria-current", "page");
  const row = page.getByTestId(`referral-row-${ids.openLink}`);
  await expect(row.getByTestId("referral-applications")).toHaveText("2");
  await page.getByTestId(`referral-copy-${ids.openLink}`).click();
  await expect(page.getByTestId(`referral-copy-${ids.openLink}-status`)).toHaveText(
    translate(appLocale, "referrals.copied"),
  );
  expect(await page.evaluate(() => navigator.clipboard.readText())).toContain(`/jobs/${ids.openJob}?ref=`);
  await expectLocalizedStrings(page, appLocale);
  for (const width of [1440, 1024, 768, 390]) {
    await page.setViewportSize({ width, height: 900 });
    await expect(page.getByTestId(`referral-copy-${ids.openLink}`)).toBeInViewport({ ratio: 1 });
    await page.screenshot({ path: testInfo.outputPath(`referrals-${width}.png`) });
  }
  expect(monitor.consoleErrors).toEqual([]);
});

scenario("gets the link from an open job", async ({ page, appLocale }, testInfo) => {
  await signIn(page);
  // The rest of the job page has no session on the live API, which would send the visitor to sign-in.
  await page.route("**/v1/countries", (route) => route.fulfill({ json: { countries: [] } }));
  await page.route("**/v1/countries/*/job-profile", (route) => route.fulfill({ status: 404, json: { status: 404 } }));
  await page.route("**/jobs/*/approvals", (route) => route.fulfill({ json: { items: [] } }));
  await page.route(
    ({ pathname }) => pathname === `/v1/business-units/${ids.businessUnit}/jobs/${ids.openJob}`,
    (route) => route.fulfill({ json: openJob }),
  );
  await page.goto(`/jobs/${ids.openJob}`);
  await expect(page.getByTestId("job-referral-get")).toBeVisible();
  await switchLocale(page, appLocale);
  await loseAnswer(page, {
    url: "**/referral-links",
    method: "POST",
    act: () => page.getByTestId("job-referral-get").click(),
    message: page.getByTestId("job-referral-error"),
    text: translate(appLocale, "referrals.unconfirmed"),
  });
  await page.getByTestId("job-referral-get").click();
  await expect(page.getByTestId("job-referral-url")).toContainText(`/jobs/${ids.openJob}?ref=`);
  await page.screenshot({ path: testInfo.outputPath("job-referral.png") });
});

scenario("writes one JobPosting script that no value can close", async ({ page, baseURL }) => {
  const monitor = new PageMonitor(page, new URL(baseURL ?? "").origin);
  const jobId = "20000000-0000-4000-8000-000000000021";
  const path = `/v1/public/organizations/${careerSiteFixtureIds.organizationSlug}/jobs/${jobId}`;
  const posting = { "@type": "JobPosting", title: "</script><!-- Engineer & more" };
  const response = await careerSiteFixture({ published: true })(new Request(new URL(path, "http://fixture.test")));
  const job = { ...((await response.json()) as object), posting_json_ld: posting };
  await useCareerSiteFixture(page, { published: true });
  await page.route("**/v1/countries", (route) => route.fulfill({ json: { countries: [] } }));
  await page.route(
    ({ pathname }) => pathname === path,
    (route) => route.fulfill({ json: job }),
  );
  await page.goto(`/careers/${careerSiteFixtureIds.organizationSlug}/jobs/${jobId}`);
  await expect(page.getByTestId("careers-job")).toBeVisible();
  const script = page.locator('script[type="application/ld+json"]');
  await expect(script).toHaveCount(1);
  const text = await script.textContent();
  expect(text).not.toContain("<");
  expect(JSON.parse(text ?? "")).toEqual(posting);
  expect(monitor.consoleErrors).toEqual([]);
});
