import type { Page } from "@playwright/test";

import { STORAGE_KEYS } from "../src/lib/preferences";
import { expect, test } from "./support/app-test";
import { expectLocalizedStrings, findContrastFailures } from "./support/audits";
import { OwnerApi, signInAs } from "./support/team-api";
import { randomUUID } from "node:crypto";

async function choose(page: Page, field: string, option: string) {
  await page.getByTestId(field).click();
  await page.getByTestId(option).click();
}

test("a compliant Colorado job goes live only after approval and disappears when filled", async ({
  account,
  app,
  browser,
  page,
}, testInfo) => {
  test.setTimeout(180_000);
  const origin = app.monitor.appOrigin;
  const owner = await OwnerApi.signIn(origin, account);
  const visitor = await browser.newContext({
    baseURL: origin,
    colorScheme: app.theme,
    recordVideo: { dir: testInfo.outputPath("visitor-video") },
  });
  try {
    await visitor.addInitScript(({ key, locale }) => localStorage.setItem(key, locale), {
      key: STORAGE_KEYS.locale,
      locale: app.locale,
    });
    const publicPage = await visitor.newPage();
    const unitId = await owner.createUnit(`Colorado ${randomUUID().slice(0, 8)}`, { countryCode: "US" });
    const recruiter = await owner.createUser("co-recruiter", "member", [
      { business_unit_id: unitId, role: "recruiter" },
    ]);
    const manager = await owner.createUser("co-manager", "member", [
      { business_unit_id: unitId, role: "hiring_manager" },
    ]);
    const title = `Support Engineer ${randomUUID().slice(0, 8)}`;
    const description =
      "Support companies younger than 10 years. <strong>Plain text</strong>\n\n- Diagnose issues\n- Improve documentation";
    await signInAs(page, origin, recruiter);
    app.signedIn();
    await app.open("/jobs");
    await page.getByTestId("job-create").click();
    await page.getByTestId("field-job-create-title").fill(title);
    await page.getByTestId("job-create-submit").click();
    await expect(page.getByTestId("job-editor")).toBeVisible();
    const jobPath = new URL(page.url()).pathname;
    const careers = `/careers/${account.organizationSlug}`;
    const publicJob = `${careers}${jobPath}`;

    async function captureLayouts(surface: Page, name: string) {
      const original = surface.viewportSize();
      await surface.evaluate(() => document.fonts.ready.then(() => undefined));
      for (const width of [1440, 1024, 768, 390]) {
        await surface.setViewportSize({ width, height: 1000 });
        await surface.evaluate(() => window.scrollTo(0, 0));
        await surface.screenshot({ path: testInfo.outputPath(`${name}-${width}.png`), fullPage: true });
      }
      if (original) await surface.setViewportSize(original);
    }

    await test.step("the legal guardrail identifies and selects blocked text", async () => {
      await choose(page, "field-job-language", "job-language-option-en-US");
      await choose(page, "field-job-contract-type", "job-contract-type-option-full_time");
      await choose(page, "field-job-subdivision", "job-subdivision-option-US-CO");
      await page.getByTestId("field-job-city").fill("Denver");
      const text = page.getByTestId("field-job-description");
      await text.fill("Support our customers, men only.");
      await page.getByTestId("job-save").click();
      await expect(page.getByTestId("job-save-status")).toBeVisible();
      const blocks = page.getByTestId("job-findings-block");
      await expect(blocks.getByRole("listitem")).toHaveCount(2);
      await expect(blocks).toContainText(app.t("jobs.workflow.rules.us.pay.range_required"));
      await expect(page.getByTestId("job-submit")).toBeDisabled();
      await captureLayouts(page, "editor");
      await blocks.getByRole("button", { name: /men only/ }).click();
      await expect(text).toBeFocused();
      expect(
        await text.evaluate((field: HTMLTextAreaElement) =>
          field.value.slice(field.selectionStart, field.selectionEnd),
        ),
      ).toBe("men only");

      await text.fill(description);
      await page.getByTestId("field-job-salary-min").fill("80000");
      await page.getByTestId("field-job-salary-max").fill("100000");
      await choose(page, "field-job-salary-period", "job-salary-period-option-year");
      await page.getByTestId("job-save").click();
      const submit = page.getByTestId("job-submit");
      await expect(submit).toBeEnabled();
      const submitUrl = new URL(`v1/business-units/${unitId}${jobPath}/submit`, app.monitor.apiBase).toString();
      app.monitor.expectErrorResponse({ url: submitUrl, status: 422 });
      await submit.click();
      await expect(page.getByTestId("job-not-ready")).toContainText(app.t("errors.fields.job.criteria_required"));
      await page.getByTestId("job-criterion-add").click();
      await page.getByTestId("field-job-criterion-0-name").fill("Customer support");
      await page.getByTestId("field-job-criterion-0-weight").fill("100");
      await page.getByTestId("job-save").click();
      await expect(submit).toBeEnabled();
      await submit.click();
    });

    const expectUnavailable = async () => {
      await publicPage.goto(publicJob);
      await expect(publicPage.getByTestId("careers-not-found")).toHaveText(app.t("jobs.careers.notFoundTitle"));
      await expect(publicPage.getByTestId("app-sidebar")).toHaveCount(0);
    };

    await test.step("a pending job stays private until another user approves it", async () => {
      await expect(page.getByTestId("job-status")).toHaveText(app.t("jobs.statuses.pending_approval"));
      await expect(page.getByTestId("job-withdraw")).toBeVisible();
      await expect(page.getByTestId("job-approve")).toHaveCount(0);
      await expectUnavailable();
      await signInAs(page, origin, manager);
      await app.open(jobPath);
      await expect(page.getByTestId("job-withdraw")).toHaveCount(0);
      await expect(page.getByTestId("job-approval-headcount")).toHaveText("1");
      await expect(page.getByTestId("job-findings-warn")).toContainText("younger than 10");
      await captureLayouts(page, "approval");
      const rejection = "Clarify which customers the team supports.";
      await page.getByTestId("job-reject").click();
      await expect(page.getByTestId("job-reject-confirm")).toBeDisabled();
      await page.getByTestId("job-reject-comment").fill(rejection);
      await page.getByTestId("job-reject-confirm").click();
      await expect(page.getByTestId("job-status")).toHaveText(app.t("jobs.statuses.draft"));
      await expect(page.getByTestId("job-approval-history")).toContainText(rejection);

      await signInAs(page, origin, recruiter);
      await app.open(jobPath);
      await page.getByTestId("job-submit").click();
      await page.getByTestId("job-withdraw").click();
      await expect(page.getByTestId("job-approval-history")).toContainText(app.t("jobs.workflow.decisions.withdrawn"));
      await page.getByTestId("job-submit").click();
      await expect(page.getByTestId("job-status")).toHaveText(app.t("jobs.statuses.pending_approval"));

      await signInAs(page, origin, manager);
      await app.open(jobPath);
      await page.getByTestId("job-approve").click();
      await expect(page.getByTestId("job-status")).toHaveText(app.t("jobs.statuses.open"));
      await expect(page.getByTestId("job-approval-history")).toContainText(app.t("jobs.workflow.decisions.approved"));
    });

    await test.step("the public list and detail show pay and plain text", async () => {
      await publicPage.goto(careers);
      await expect(publicPage.locator("html")).toHaveAttribute("lang", app.locale);
      const pay = new Intl.NumberFormat(app.locale, { style: "currency", currency: "USD" }).formatRange(80000, 100000);
      await expect(publicPage.getByTestId("careers-job-pay")).toHaveText(
        app.t("jobs.salaryPerPeriod.year", { amount: pay }),
      );
      await captureLayouts(publicPage, "careers-list");
      await publicPage.getByRole("link", { name: title }).click();
      await expect(publicPage).toHaveURL(new URL(publicJob, origin).toString());
      await expect(publicPage.getByTestId("careers-job-pay")).toHaveText(
        app.t("jobs.salaryPerPeriod.year", { amount: pay }),
      );
      await expect(publicPage.getByTestId("careers-contract-type")).toHaveText(
        app.t("jobs.contractTypes.us.full_time"),
      );
      const content = publicPage.getByTestId("careers-description");
      await expect(content).toHaveAttribute("lang", "en-US");
      await expect(content.getByRole("listitem")).toHaveCount(2);
      await expect(content.locator("p")).toContainText("<strong>Plain text</strong>");
      await expect(content.locator("strong")).toHaveCount(0);
      await expectLocalizedStrings(publicPage, app.locale);
      expect(await findContrastFailures(publicPage)).toEqual([]);
      await captureLayouts(publicPage, "careers-detail");
    });

    await test.step("filling the final opening removes the listing", async () => {
      await signInAs(page, origin, recruiter);
      await app.open(jobPath);
      await expect(page.getByTestId("job-public-link")).toHaveAttribute("href", publicJob);
      await page.getByTestId("job-opening-fill-0").click();
      await expect(page.getByTestId("job-status")).toHaveText(app.t("jobs.statuses.filled"));
      await expectUnavailable();
      await page.getByTestId("job-opening-reopen-0").click();
      await expect(page.getByTestId("job-status")).toHaveText(app.t("jobs.statuses.open"));
      await publicPage.reload();
      await expect(publicPage.getByRole("heading", { name: title })).toBeVisible();
      await page.getByTestId("job-opening-cancel-0").click();
      await expect(page.getByTestId("job-status")).toHaveText(app.t("jobs.statuses.closed"));
      await expect(page.getByTestId("job-opening-reopen-0")).toHaveCount(0);
      await expectUnavailable();
    });
  } finally {
    await visitor.close();
    await owner.dispose();
  }
});
