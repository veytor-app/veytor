/**
 * The unit's public profile, a job's `valid_through`, and the postal code note (career builder spec
 * §5.1, §5.2, §7.2), against the real API: the owner of a new unit saves, reloads, and clears each
 * of the three unit fields; sets `valid_through` on a draft; and changes and clears it on an open
 * job. Runs in every project: `en-US` and `pt-BR`, Light and Dark.
 */
import { type AppDriver, expect, test } from "./support/app-test";
import { animationsFinished, findContrastFailures } from "./support/audits";
import { createActiveUnit, createOpenJob } from "./support/career-journey";
import { OwnerApi } from "./support/team-api";
import { randomUUID } from "node:crypto";

const PROFILE = {
  summary: "We move fresh food between farms and city shops.\nMost of us work in the field.",
  website: "https://example.com/careers",
} as const;

/** The global criteria of the page; the requests are the ones this journey makes it send. */
async function audit(app: AppDriver, pageHeadingKey: string, screenshot: string): Promise<void> {
  await app.expectGlobalCriteria(pageHeadingKey, { apiRequests: app.monitor.apiRequests() });
  await app.page.screenshot({ path: screenshot, fullPage: true });
}

/** Clicks `testId` and returns the status of the `method` request to `url` it sends. */
async function send(app: AppDriver, testId: string, method: string, url: string): Promise<number> {
  const answer = app.page.waitForResponse((r) => r.url() === url && r.request().method() === method);
  await app.page.getByTestId(testId).click();
  return (await answer).status();
}

test("unit profile and posting date are saved, read again, and cleared", async ({ app, page, account }, testInfo) => {
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  const unit = await createActiveUnit(app, owner);
  const api = (path: string) => new URL(path, app.monitor.apiBase).toString();
  const unitUrl = api(`v1/business-units/${unit}`);

  try {
    const openDialog = async () => {
      await page.getByTestId(`business-unit-row-${unit}`).getByTestId("business-unit-edit").click();
      await expect(page.getByTestId("business-unit-dialog")).toBeVisible();
    };
    const choose = async (option: string) => {
      await page.getByTestId("field-industry").click();
      await page.getByTestId(`industry-option-${option}`).click();
      await expect(page.getByTestId("industry-options")).toBeHidden();
    };

    await test.step("the three unit fields save and load again", async () => {
      await app.open("/settings/business-units");
      await openDialog();
      await choose("logistics_supply_chain");
      await page.getByTestId("field-company-summary").fill(PROFILE.summary);
      await page.getByTestId("field-website").fill("http://example.com");
      await page.getByTestId("business-unit-submit").click();
      await expect(page.getByTestId("field-website-error")).toHaveText(
        app.t("settings.businessUnits.validation.websiteFormat"),
      );
      await page.getByTestId("field-website").fill(PROFILE.website);
      expect(await send(app, "business-unit-submit", "PATCH", unitUrl)).toBe(200);
      await expect(page.getByTestId("business-unit-dialog")).toBeHidden();
      await page.reload();
      await openDialog();
      await expect(page.getByTestId("field-industry")).toHaveText(
        app.t("settings.businessUnits.verticals.logistics_supply_chain"),
      );
      await expect(page.getByTestId("field-company-summary")).toHaveValue(PROFILE.summary);
      await expect(page.getByTestId("field-website")).toHaveValue(PROFILE.website);
      await audit(app, "nav.settingsBusinessUnits", testInfo.outputPath("unit-profile.png"));
    });

    await test.step("an emptied field clears it", async () => {
      await choose("none");
      await page.getByTestId("field-company-summary").fill("");
      await page.getByTestId("field-website").fill("");
      expect(await send(app, "business-unit-submit", "PATCH", unitUrl)).toBe(200);
      await expect(page.getByTestId("business-unit-dialog")).toBeHidden();
      await page.reload();
      await openDialog();
      await expect(page.getByTestId("field-industry")).toHaveText(app.t("settings.businessUnits.form.industryNone"));
      await expect(page.getByTestId("field-company-summary")).toHaveValue("");
      await expect(page.getByTestId("field-website")).toHaveValue("");
    });

    const validThrough = page.getByTestId("field-job-valid-through");

    await test.step("a draft saves valid_through and says the postal code is public", async () => {
      await page.goto("/jobs");
      await page.getByTestId("job-create").click();
      await page.getByTestId("field-job-create-title").fill(`Driver ${randomUUID().slice(0, 8)}`);
      await page.getByTestId("job-create-submit").click();
      await expect(page.getByTestId("job-editor")).toBeVisible();
      const jobUrl = api(`v1/business-units/${unit}/jobs/${new URL(page.url()).pathname.split("/").at(-1)}`);
      await expect(page.getByTestId("field-job-postal-code")).toHaveAccessibleDescription(
        app.t("jobs.editor.fields.postalCodeHint"),
      );
      await validThrough.fill("2030-03-15");
      expect(await send(app, "job-save", "PATCH", jobUrl)).toBe(200);
      await page.reload();
      await expect(validThrough).toHaveValue("2030-03-15");
      await audit(app, "jobs.editor.pageTitle", testInfo.outputPath("draft-valid-through.png"));
    });

    await test.step("an open job changes and clears valid_through", async () => {
      const job = await createOpenJob(app, unit, `Planner ${randomUUID().slice(0, 8)}`);
      const url = api(`v1/business-units/${unit}/jobs/${job.id}/valid-through`);
      await page.goto(`/jobs/${job.id}`);
      await expect(page.getByTestId("page-job")).toHaveAttribute("data-editable", "false");
      await expect(page.getByTestId("page-job")).toContainText(app.t("jobs.editor.readOnlyOpen"));
      // The keyboard reaches the save button and sends the date.
      await validThrough.fill("2030-04-01");
      const saved = page.waitForResponse((r) => r.url() === url && r.request().method() === "PUT");
      await page.getByTestId("job-valid-through-save").press("Enter");
      expect((await saved).status()).toBe(200);
      await expect(page.getByTestId("job-valid-through-status")).toHaveText(app.t("jobs.editor.saved"));
      await page.reload();
      await expect(validThrough).toHaveValue("2030-04-01");
      // A half-typed day sends nothing and keeps the stored one.
      let writes = 0;
      page.on("request", (request) => {
        if (request.url() === url && request.method() === "PUT") writes += 1;
      });
      await validThrough.focus();
      await validThrough.press("Backspace");
      await page.getByTestId("job-valid-through-save").click();
      await expect(page.getByTestId("field-job-valid-through-error")).toHaveText(
        app.t("jobs.editor.validation.dateInvalid"),
      );
      expect(writes).toBe(0);
      await page.reload();
      await expect(validThrough).toHaveValue("2030-04-01");
      // With an edit pending, so that the button is enabled. Not the whole audit: the approval
      // history splits its translated sentences around the names.
      await validThrough.fill("");
      await expect(page.getByTestId("job-valid-through-save")).toBeEnabled();
      await animationsFinished(page);
      expect(await findContrastFailures(page), `contrast in ${app.theme} mode`).toEqual([]);
      await page.screenshot({ path: testInfo.outputPath("open-valid-through.png"), fullPage: true });
      expect(await send(app, "job-valid-through-save", "PUT", url)).toBe(200);
      await page.reload();
      await expect(validThrough).toHaveValue("");

      // Emptying the rest of a half-typed day clears the stored one, and the error goes.
      await validThrough.fill("2030-04-01");
      expect(await send(app, "job-valid-through-save", "PUT", url)).toBe(200);
      await page.reload();
      await validThrough.focus();
      await validThrough.press("Backspace");
      await page.getByTestId("job-valid-through-save").click();
      await expect(page.getByTestId("field-job-valid-through-error")).toBeVisible();
      await validThrough.focus();
      for (const key of ["Backspace", "ArrowRight", "Backspace", "ArrowRight", "Backspace"]) {
        await validThrough.press(key);
      }
      await expect.poll(() => validThrough.evaluate((input: HTMLInputElement) => input.validity.badInput)).toBe(false);
      expect(await send(app, "job-valid-through-save", "PUT", url)).toBe(200);
      await expect(page.getByTestId("job-valid-through-status")).toHaveText(app.t("jobs.editor.saved"));
      await expect(page.getByTestId("field-job-valid-through-error")).toBeHidden();
      await expect(validThrough).not.toHaveAttribute("aria-invalid", "true");

      // Closed elsewhere while the page is open: the refusal stays on screen.
      await validThrough.fill("2030-05-01");
      const closed = await page.request.post(api(`v1/business-units/${unit}/jobs/${job.id}/close`), {
        headers: { Origin: app.monitor.appOrigin },
      });
      expect(closed.status(), "close the job").toBe(200);
      app.monitor.expectErrorResponse({ url, status: 409 });
      expect(await send(app, "job-valid-through-save", "PUT", url)).toBe(409);
      await expect(page.getByTestId("job-valid-through-form")).toBeHidden();
      await expect(page.getByTestId("job-valid-through-error")).toHaveText(app.t("jobs.validThrough.conflict"));
    });
  } finally {
    await owner.archiveUnit(unit);
    await owner.dispose();
  }
});
