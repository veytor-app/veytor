import { expect, type Page, test } from "@playwright/test";

import type { AppOptions } from "./support/app-test";
import { expectLocalizedStrings, PageMonitor } from "./support/audits";
import {
  type FastApplyFixtureOptions,
  fastApplyFixtureCode,
  fastApplyFixtureIds as ids,
  installFastApplyFixture,
} from "./support/fast-apply";
import { translate } from "./support/locale-bundles";

const scenario = test.extend<AppOptions>({
  appLocale: ["en-US", { option: true }],
  appTheme: ["light", { option: true }],
});
scenario.use({ viewport: { width: 390, height: 844 } });

const applyPath = `/careers/${ids.organizationSlug}/jobs/${ids.job}/apply`;

async function openForm(page: Page, locale: AppOptions["appLocale"], options?: FastApplyFixtureOptions) {
  await installFastApplyFixture(page, options);
  await page.goto(applyPath);
  await expect(page.getByTestId("apply-form")).toBeVisible();
  if (locale !== "en-US") {
    await page.getByTestId("locale-switcher").click();
    await page.getByTestId(`locale-option-${locale}`).click();
    await expect(page.locator("html")).toHaveAttribute("lang", locale);
  }
}

async function fill(page: Page) {
  await page.getByTestId("apply-full_name").fill("Example Candidate");
  await page.getByTestId("apply-resume").setInputFiles({
    name: "resume.jpg",
    mimeType: "image/jpeg",
    buffer: Buffer.from([0xff, 0xd8, 0xff, 0xe0]),
  });
  await page.getByTestId(`apply-question-${ids.question}-yes`).check();
}

scenario("applies by email, with no consent ticked", async ({ page, appLocale }, testInfo) => {
  await openForm(page, appLocale);
  await expect(page.getByTestId("apply-contact-toggle")).toHaveCount(0);
  await expect(page.getByTestId("apply-consent-ai_scoring")).not.toBeChecked();
  await expect(page.getByTestId("apply-consent-talent_pool")).not.toBeChecked();
  await page.getByTestId("apply-submit").click();
  await expect(page.getByTestId("apply-error-email")).toHaveText(
    translate(appLocale, "jobs.fastApply.errors.emailRequired"),
  );
  await fill(page);
  await page.getByTestId("apply-email").fill("candidate@example.test");
  await expect(page.getByTestId(/^apply-error-/)).toHaveCount(0);
  await page.screenshot({ path: testInfo.outputPath("apply-form.png"), fullPage: true });
  await page.getByTestId("apply-submit").click();
  await expect(page.getByTestId("apply-reference")).toHaveText("0123-ABCD");
  await expect(page.getByTestId("apply-receipt-text")).toHaveText(translate(appLocale, "jobs.fastApply.receipt.email"));
  await expect(page.getByTestId("apply-code")).toHaveCount(0);
  await page.screenshot({ path: testInfo.outputPath("apply-receipt.png"), fullPage: true });
});

scenario("applies by phone and confirms with the code", async ({ page, appLocale, baseURL }) => {
  const monitor = new PageMonitor(page, new URL(baseURL ?? "").origin);
  await openForm(page, appLocale, { contact: "phone" });
  await page.getByTestId("apply-contact-toggle").click();
  await expect(page.getByTestId("apply-email")).toHaveCount(0);
  await fill(page);
  await page.getByTestId("apply-phone").fill("+1 202 555 0100");
  await page.getByTestId("apply-submit").click();
  await expect(page.getByTestId("apply-receipt-text")).toHaveText(translate(appLocale, "jobs.fastApply.receipt.phone"));
  expect(monitor.consoleErrors).toEqual([]);
  await page.getByTestId("apply-code").fill("000000");
  await page.getByTestId("apply-code-confirm").click();
  await expect(page.getByTestId("apply-code-error")).toHaveText(
    translate(appLocale, "jobs.fastApply.code.errors.code"),
  );
  await page.getByTestId("apply-code-resend").click();
  await expect(page.getByTestId("apply-code-status")).toHaveText(translate(appLocale, "jobs.fastApply.code.resent"));
  await page.getByTestId("apply-code").fill(fastApplyFixtureCode);
  await page.getByTestId("apply-code-confirm").click();
  await expect(page.getByTestId("confirmation-consent-none_ticked")).toBeVisible();
  await expectLocalizedStrings(page, appLocale);
});

scenario("keeps the fields and the file when the questions changed", async ({ page, appLocale }) => {
  await openForm(page, appLocale, { submitProblem: { status: 409, type: "form-changed" } });
  await fill(page);
  await page.getByTestId("apply-email").fill("candidate@example.test");
  await page.getByTestId("apply-submit").click();
  await expect(page.getByTestId("apply-error")).toHaveText(translate(appLocale, "jobs.fastApply.errors.formChanged"));
  await expect(page.getByTestId(`apply-question-${ids.question}-yes`)).not.toBeChecked();
  await expect(page.getByTestId("apply-email")).toHaveValue("candidate@example.test");
  await page.getByTestId(`apply-question-${ids.question}-no`).check();
  // The file is still chosen, so answering again is all it takes.
  await page.getByTestId("apply-submit").click();
  await expect(page.getByTestId("apply-reference")).toBeVisible();
});

scenario("lists from the emailed link and confirms only on request", async ({ page, appLocale, baseURL }, testInfo) => {
  const monitor = new PageMonitor(page, new URL(baseURL ?? "").origin);
  await openForm(page, appLocale);
  await page.goto(`/privacy/${ids.organizationSlug}/confirm#token=fixture-link`);
  await expect(page.getByTestId(`submission-${ids.submission}`)).toBeVisible();
  await expect(page).not.toHaveURL(/token/);
  await expect(page.getByTestId("submission-linked")).toBeVisible();
  await expect(page.getByTestId("submission-reference")).toHaveText("0123-ABCD");
  await expect(page.getByTestId("to-confirm-result")).toHaveCount(0);
  await expectLocalizedStrings(page, appLocale);
  await page.screenshot({ path: testInfo.outputPath("to-confirm.png"), fullPage: true });
  await page.getByTestId(`submission-confirm-${ids.submission}`).click();
  await expect(page.getByTestId("confirmation-consent-granted")).toBeVisible();
  await expect(page.getByTestId("to-confirm-done")).toBeVisible();
  expect(monitor.consoleErrors).toEqual([]);
  await page.getByTestId("to-confirm-sign-out").click();
  await expect(page).toHaveURL(new RegExp(`/privacy/${ids.organizationSlug}(\\?|$)`));
});

scenario("says that a closed job deleted the submission", async ({ page, appLocale }) => {
  await openForm(page, appLocale, { jobClosed: true });
  await page.goto(`/privacy/${ids.organizationSlug}/confirm#token=fixture-link`);
  await page.getByTestId(`submission-confirm-${ids.submission}`).click();
  await expect(page.getByTestId("to-confirm-jobClosed")).toHaveText(
    translate(appLocale, "jobs.fastApply.code.errors.jobClosed"),
  );
  await expect(page.getByTestId(`submission-${ids.submission}`)).toHaveCount(0);
});
