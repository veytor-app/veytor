// The talent pool form behind a career site's button, over mocked public responses.

import { expect, type Page, test } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import type { AppOptions } from "./support/app-test";
import { expectLocalizedStrings, findContrastFailures, PageMonitor } from "./support/audits";
import { fastApplyForm } from "./support/fast-apply";
import { chooseLocale } from "./support/locale";
import { translate } from "./support/locale-bundles";

const scenario = test.extend<AppOptions>({
  appLocale: ["en-US", { option: true }],
  appTheme: ["light", { option: true }],
});
scenario.use({ viewport: { width: 390, height: 844 } });

type Schema = components["schemas"];

const site = "/careers/northstar/engineering";
const apiSite = "/v1/public/organizations/northstar/career-sites/engineering";
const formPage = `${site}/talent-pool`;

const form: Schema["TalentPoolForm"] = {
  files: fastApplyForm.files,
  form_revision: fastApplyForm.form_revision,
  privacy: fastApplyForm.privacy,
};

const withNewNotice: Schema["TalentPoolForm"] = {
  ...form,
  privacy: {
    ...form.privacy,
    privacy_notice: { ...form.privacy.privacy_notice, version: 2, sha256: "b".repeat(64) },
  },
};

type Problem = { status: number; type: string };

/** Serves the form and takes submissions; `refusal` answers the first one. Returns the bodies sent. */
async function serve(page: Page, { refusal, gone = false }: { refusal?: Problem; gone?: boolean } = {}) {
  const sent: string[] = [];
  let refuse = refusal;
  let current = form;
  const problem = ({ status, type }: Problem) => ({
    status,
    contentType: "application/problem+json",
    body: JSON.stringify({ type: `urn:talvoro:problem:${type}`, title: type, status }),
  });
  // The page reads the site for its language before it asks for the form.
  await page.route(
    ({ pathname }) => pathname === apiSite,
    (route) => route.fulfill({ json: { language: "en-US" } }),
  );
  await page.route(
    ({ pathname }) => pathname === `${apiSite}/talent-pool-form`,
    (route) => route.fulfill(gone ? problem({ status: 404, type: "not-found" }) : { json: current }),
  );
  await page.route(
    ({ pathname }) => pathname === `${apiSite}/talent-pool-submissions`,
    async (route) => {
      sent.push(route.request().postData() ?? "");
      if (refuse) {
        const answer = problem(refuse);
        if (refuse.type === "notice-changed") current = withNewNotice;
        refuse = undefined;
        return route.fulfill(answer);
      }
      const receipt: Schema["ApplicationReceipt"] = {
        reference: "0123-ABCD",
        confirmation_token: null,
        challenge_token: null,
      };
      return route.fulfill({ status: 202, json: receipt });
    },
  );
  return sent;
}

async function open(page: Page, locale: AppOptions["appLocale"]) {
  await page.goto(formPage);
  await expect(page.getByTestId("pool-form")).toBeVisible();
  if (locale !== "en-US") {
    await chooseLocale(page, locale);
    await expect(page.locator("html")).toHaveAttribute("lang", locale);
  }
}

async function fill(page: Page) {
  await page.getByTestId("apply-full_name").fill("Example Candidate");
  await page.getByTestId("apply-email").fill("candidate@example.test");
  await page.getByTestId("apply-resume").setInputFiles({
    name: "resume.jpg",
    mimeType: "image/jpeg",
    buffer: Buffer.from([0xff, 0xd8, 0xff, 0xe0]),
  });
}

scenario("joins the talent pool only with its consent", async ({ page, appLocale, baseURL }, testInfo) => {
  const monitor = new PageMonitor(page, new URL(baseURL ?? "").origin);
  const sent = await serve(page);
  await open(page, appLocale);
  await expect(page.getByTestId("pool-back")).toHaveAttribute("href", site);
  await expect(page.getByTestId("apply-consent-talent_pool")).not.toBeChecked();
  await expect(page.getByTestId("apply-consent-ai_scoring")).not.toBeChecked();
  await fill(page);
  await page.getByTestId("pool-submit").click();
  await expect(page.getByTestId("apply-error-consent-talent_pool")).toHaveText(
    translate(appLocale, "jobs.fastApply.errors.consentRequired"),
  );
  await expect(page.getByTestId("apply-consent-talent_pool")).toBeFocused();
  expect(sent).toHaveLength(0);
  await expectLocalizedStrings(page, appLocale, {
    // The shared field appends its "(optional)" after a space the audit trims.
    literals: /Northstar|Fixture|privacy@example\.test|^\((optional|opcional)\)$/,
  });
  expect(await findContrastFailures(page, '[data-testid="pool-form"]')).toEqual([]);
  await page.screenshot({ path: testInfo.outputPath("talent-pool-form.png"), fullPage: true });
  await page.getByTestId("apply-consent-talent_pool").check();
  await page.getByTestId("pool-submit").click();
  await expect(page.getByTestId("apply-reference")).toHaveText("0123-ABCD");
  await expect(page.getByTestId("apply-receipt-text")).toHaveText(translate(appLocale, "jobs.poolForm.receipt.email"));
  await page.screenshot({ path: testInfo.outputPath("talent-pool-receipt.png"), fullPage: true });
  expect(sent).toHaveLength(1);
  expect(sent[0]).toContain('"purpose":"talent_pool"');
  expect(sent[0]).not.toContain("ai_scoring");
  expect(sent[0]).not.toContain("knockout_answers");
  expect(sent[0]).not.toContain("tax_id");
  expect(monitor.consoleErrors).toEqual([]);
});

scenario("asks for the consent again when the notice changed", async ({ page, appLocale }) => {
  const sent = await serve(page, { refusal: { status: 409, type: "notice-changed" } });
  await open(page, appLocale);
  await fill(page);
  await page.getByTestId("apply-consent-talent_pool").check();
  await page.getByTestId("pool-submit").click();
  await expect(page.getByTestId("pool-notice-changed")).toHaveText(
    translate(appLocale, "jobs.fastApply.errors.noticeChanged"),
  );
  await expect(page.getByTestId("apply-consent-talent_pool")).not.toBeChecked();
  await expect(page.getByTestId("apply-email")).toHaveValue("candidate@example.test");
  expect(sent).toHaveLength(1);
});

scenario("words a refused submission for the talent pool", async ({ page, appLocale }) => {
  await serve(page, { refusal: { status: 429, type: "rate-limited" } });
  await open(page, appLocale);
  await fill(page);
  await page.getByTestId("apply-consent-talent_pool").check();
  await page.getByTestId("pool-submit").click();
  await expect(page.getByTestId("pool-error")).toHaveText(translate(appLocale, "jobs.poolForm.errors.rateLimited"));
});

scenario("is not found where the site offers no talent pool", async ({ page }) => {
  await serve(page, { gone: true });
  await page.goto(formPage);
  await expect(page.getByTestId("pool-not-found")).toBeVisible();
  await expect(page.getByTestId("pool-form")).toHaveCount(0);
});
