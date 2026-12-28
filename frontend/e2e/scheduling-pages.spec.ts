/**
 * Interview scheduling spec S5 items 1, 2 and 6: a recruiter saves working hours and manages an
 * interviewer pool against the real API, keyboard included. Runs in every project: `en-US` and
 * `pt-BR`, Light and Dark.
 */
import type { TestInfo } from "@playwright/test";

import { type AppDriver, expect, test } from "./support/app-test";
import { expectLocalizedStrings, findContrastFailures } from "./support/audits";
import { OwnerApi, signInAs } from "./support/team-api";
import { randomUUID } from "node:crypto";

async function audit(app: AppDriver, testInfo: TestInfo, name: string) {
  await app.monitor.idle();
  await expectLocalizedStrings(app.page, app.locale);
  await expect.poll(() => findContrastFailures(app.page), { message: `contrast of ${name}` }).toEqual([]);
  for (const width of [1440, 1280, 1024, 768, 390]) {
    await app.page.setViewportSize({ width, height: width === 1280 ? 720 : 900 });
    expect(
      await app.page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth),
      `${name} scrolls sideways at ${width}px`,
    ).toBeLessThanOrEqual(0);
    await app.page.screenshot({
      path: testInfo.outputPath(`${name}-${width}-${testInfo.project.name}.png`),
      animations: "disabled",
    });
  }
  await app.page.setViewportSize({ width: 1280, height: 720 });
}

test("working hours and interviewer pools", async ({ app, page }, testInfo) => {
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, app.account);
  const suffix = randomUUID().slice(0, 8);
  try {
    const unit = await owner.createUnit(`Scheduling ${suffix}`);
    const memberships = [{ business_unit_id: unit, role: "recruiter" as const }];
    const ana = await owner.createUser("ana", "member", memberships, `Ana ${suffix}`);
    const bruno = await owner.createUser("bruno", "member", memberships, `Bruno ${suffix}`);
    await signInAs(page, app.monitor.appOrigin, ana);
    app.signedIn();

    await test.step("working hours", async () => {
      await app.open("/settings/calendar");
      const zone = page.getByTestId("hours-time-zone");
      await expect(zone).toHaveValue(await page.evaluate(() => Intl.DateTimeFormat().resolvedOptions().timeZone));
      await expect(page.getByTestId("hours-buffer")).toHaveValue("15");
      await expect(page.getByTestId("hours-daily-cap")).toHaveValue("3");

      await zone.fill("America/Sao_Paulo");
      await page.getByTestId("hours-add-mon").press("Enter");
      await page.getByTestId("hours-end-mon-0").fill("18:00");
      await page.getByTestId("hours-copy-mon").click();
      await expect(page.getByTestId("hours-end-fri-0")).toHaveValue("18:00");

      // The server's refusals land on their fields.
      await page.getByTestId("hours-start-tue-0").fill("09:10");
      await page.getByTestId("hours-daily-cap").fill("99");
      app.monitor.expectErrorResponse({ url: /\/v1\/me\/scheduling-preferences$/, status: 422 });
      await page.getByTestId("hours-save").click();
      await expect(page.getByTestId("field-tue-error")).toHaveText(app.t("errors.fields.scheduling.hours_invalid"));
      await expect(page.getByTestId("field-daily-cap-error")).toHaveText(
        app.t("errors.fields.scheduling.daily_cap_invalid"),
      );
      await audit(app, testInfo, "working-hours-errors");

      await page.getByTestId("hours-start-tue-0").fill("09:15");
      await page.getByTestId("hours-daily-cap").fill("4");
      await page.getByTestId("hours-save").click();
      await expect(page.getByTestId("hours-saved")).toHaveText(app.t("settings.workingHours.saved"));

      await page.reload();
      await expect(zone).toHaveValue("America/Sao_Paulo");
      await expect(page.getByTestId("hours-start-tue-0")).toHaveValue("09:15");
      await expect(page.getByTestId("hours-daily-cap")).toHaveValue("4");
      await audit(app, testInfo, "working-hours");

      // A refetch that fails later keeps the form and what was typed.
      await page.clock.install();
      await page.reload();
      await expect(zone).toHaveValue("America/Sao_Paulo");
      await page.getByTestId("hours-daily-cap").fill("7");
      const preferences = /\/v1\/me\/scheduling-preferences$/;
      let failed = 0;
      app.monitor.expectErrorResponse({ url: preferences, status: 500 });
      await page.route(preferences, async (route) => {
        await route.fulfill({ status: 500, contentType: "application/problem+json", body: "{}" });
        failed += 1;
      });
      await page.clock.fastForward("01:00");
      await page.evaluate(() => window.dispatchEvent(new Event("visibilitychange")));
      // The read and its two retries, whose delays run on the installed clock.
      await expect
        .poll(async () => {
          await page.clock.runFor(5_000);
          return failed;
        })
        .toBe(3);
      await app.monitor.idle();
      await page.clock.runFor(1_000);
      await expect(page.getByTestId("hours-daily-cap")).toHaveValue("7");
      await expect(page.getByTestId("hours-load-error")).toHaveCount(0);
      await page.unroute(preferences);
    });

    await test.step("interviewer pools", async () => {
      await page.goto("/settings/interviewer-pools");
      await expect(page.getByTestId("pools-empty")).toBeVisible();
      await audit(app, testInfo, "pools-empty");

      await page.getByTestId("pool-create").click();
      app.monitor.expectErrorResponse({ url: /\/interviewer-pools$/, status: 422 });
      await page.getByTestId("pool-save").click();
      await expect(page.getByTestId("field-pool-name-error")).toHaveText(app.t("errors.fields.pool.name_invalid"));
      await page.getByTestId("pool-name").fill(`Panel ${suffix}`);
      for (const user of [ana, bruno]) {
        await page.getByTestId("pool-add-member").click();
        await page.getByTestId(`pool-option-${user.id}`).click();
        // The list hands the focus back once its closing animation ends; a key pressed before loses it.
        await expect(page.getByTestId("pool-add-member")).toBeFocused();
      }
      // By keyboard: the focus stays on the button that moved its row.
      await page.getByTestId(`pool-move-up-${bruno.id}`).press("Enter");
      await expect(page.getByTestId(`pool-move-up-${bruno.id}`)).toBeFocused();
      await expect(page.getByTestId("pool-form-member").first()).toHaveAttribute("data-user", bruno.id);
      await audit(app, testInfo, "pool-dialog");
      await page.getByTestId("pool-save").click();
      await expect(page.getByTestId("pool-dialog")).toBeHidden();

      const members = page.getByTestId("pool-member");
      await expect(members).toHaveCount(2);
      await expect(members.first()).toHaveAttribute("data-user", bruno.id);
      // Nobody has a calendar connection.
      await expect(page.getByTestId("pool-eligibility").first()).toHaveText(
        app.t("settings.interviewerPools.eligibility.not_connected"),
      );
      await audit(app, testInfo, "pools");

      await page.getByTestId("pool-edit").click();
      await page.getByTestId("pool-allocation-least_busy").check();
      await page.getByTestId(`pool-remove-${bruno.id}`).click();
      await page.getByTestId("pool-save").click();
      await expect(members).toHaveCount(1);
      await expect(page.getByTestId("pool-card")).toContainText(
        app.t("settings.interviewerPools.allocations.least_busy.label"),
      );

      await page.getByTestId("pool-archive").click();
      await page.getByTestId("pool-archive-confirm").click();
      await expect(page.getByTestId("pools-empty")).toBeVisible();
      await page.getByTestId("pools-show-archived").click();
      await expect(page.getByTestId("pool-card")).toContainText(app.t("settings.interviewerPools.archived"));
      await expect(page.getByTestId("pool-edit")).toHaveCount(0);
    });
  } finally {
    await owner.dispose();
  }
});
