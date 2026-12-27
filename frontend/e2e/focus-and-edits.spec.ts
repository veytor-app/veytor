// Focus after dialogs, saves, moves and a sent application, and the question before unsaved job
// edits are dropped.

import type { Locator, Page } from "@playwright/test";

import { expect, test } from "./support/app-test";
import {
  confirmByEmail,
  createActiveUnit,
  createOpenJob,
  fastApply,
  publishSite,
  visitorOnPhone,
} from "./support/career-journey";
import { signInToPortal } from "./support/portal";
import { OwnerApi, uniqueEmail } from "./support/team-api";
import { randomUUID } from "node:crypto";

test("focus returns from a dialog, and unsaved job edits are asked about", async ({ app, page, account }) => {
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    await app.signIn();
    await createActiveUnit(app, owner);
    await app.open("/jobs");

    const create = page.getByTestId("job-create");
    await create.focus();
    await page.keyboard.press("Enter");
    await expect(page.getByTestId("job-create-dialog")).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(create).toBeFocused();

    await page.keyboard.press("Enter");
    const title = `Focus role ${randomUUID().slice(0, 8)}`;
    await page.getByTestId("field-job-create-title").fill(title);
    await page.getByTestId("job-create-submit").click();
    const field = page.getByTestId("field-job-title");
    await expect(field).toHaveValue(title);
    const editor = page.url();
    const question = page.getByTestId("job-leave");

    // Nothing edited: no question.
    await page.getByTestId("job-back").click();
    await expect(page.getByTestId("page-jobs")).toBeVisible();
    await expect(question).toHaveCount(0);
    await page.goBack();
    await expect(field).toHaveValue(title);

    await field.fill(`${title} edited`);
    await page.getByTestId("job-back").click();
    await expect(question).toContainText(app.t("jobs.editor.leave.title"));
    await page.getByTestId("job-leave-stay").click();
    await expect(page.getByTestId("job-back")).toBeFocused();
    await page.goBack();
    await page.getByTestId("job-leave-stay").click();
    await expect(question).toHaveCount(0);
    expect(page.url()).toBe(editor);

    const asked = page.waitForEvent("dialog");
    const reload = page.evaluate(() => window.location.reload());
    const prompt = await asked;
    expect(prompt.type()).toBe("beforeunload");
    await prompt.dismiss();
    await reload;
    await expect(field).toHaveValue(`${title} edited`);

    const save = page.getByTestId("job-save");
    await save.focus();
    await page.keyboard.press("Enter");
    await expect(page.getByTestId("job-save-status")).toBeVisible();
    await expect(save).toBeFocused();
    await page.getByTestId("job-back").click();
    await expect(page.getByTestId("page-jobs")).toBeVisible();

    await page.goBack();
    await field.fill(`${title} dropped`);
    await page.getByTestId("job-back").click();
    await page.getByTestId("job-leave-confirm").click();
    await expect(page.getByTestId("page-jobs")).toBeVisible();

    // The revoked key's button is gone when its dialog closes.
    await app.open("/settings/api-keys");
    const name = `Focus key ${randomUUID().slice(0, 8)}`;
    const open = page.getByTestId("api-keys-create-open");
    await open.click();
    await page.keyboard.press("Escape");
    await expect(open).toBeFocused();
    // Created through the API, so no key is ever on screen or in the video.
    const created = await page.request.post(new URL("v1/api-keys", app.monitor.apiBase).toString(), {
      headers: { Origin: app.monitor.appOrigin },
      data: { name, grant: { role: "admin" } },
    });
    expect(created.status(), "create a key").toBe(201);
    await page.reload();
    const row = page.getByRole("row").filter({ hasText: name });
    await row.getByTestId("api-key-revoke").click();
    await page.getByTestId("api-key-revoke-confirm").click();
    await expect(row.getByTestId("api-key-revoke")).toHaveCount(0);
    await expect(page.getByTestId("page-settings-api-keys").getByRole("heading", { level: 1 })).toBeFocused();
  } finally {
    await owner.dispose();
  }
});

test("switching the business unit asks about unsaved job edits", async ({ app, page, account }) => {
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    await app.signIn();
    await createActiveUnit(app, owner);
    const otherId = await owner.createUnit(`Design ${randomUUID().slice(0, 8)}`, { countryCode: "US" });
    await app.open("/jobs");
    await page.getByTestId("job-create").click();
    const title = `Unit role ${randomUUID().slice(0, 8)}`;
    await page.getByTestId("field-job-create-title").fill(title);
    await page.getByTestId("job-create-submit").click();
    const field = page.getByTestId("field-job-title");
    await expect(field).toHaveValue(title);
    const trigger = page.getByTestId("business-unit-switcher-trigger");
    const switchTo = async (unitId: string) => {
      await trigger.click();
      await page.getByTestId(`business-unit-option-${unitId}`).click();
    };

    await field.fill(`${title} edited`);
    await switchTo(otherId);
    const question = page.getByTestId("job-leave");
    await expect(question).toContainText(app.t("jobs.editor.leave.description"));
    await page.getByTestId("job-leave-stay").click();
    await expect(question).toHaveCount(0);
    await expect(field).toHaveValue(`${title} edited`);
    await expect(trigger).toBeFocused();

    // The job is not one of the other unit's.
    const missing = `v1/business-units/${otherId}/jobs/${new URL(page.url()).pathname.split("/").pop()}`;
    app.monitor.expectErrorResponse({ url: new URL(missing, app.monitor.apiBase).toString(), status: 404 });
    await switchTo(otherId);
    await page.getByTestId("job-leave-confirm").click();
    await expect(question).toHaveCount(0);
    await expect(field).toHaveCount(0);
    await expect(page.getByTestId("business-unit-current-country")).toHaveText("US");
  } finally {
    await owner.dispose();
  }
});

test("a dialog that no click opened does not focus an older clicked control", async ({ app, page, account }) => {
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    await app.signIn();
    await createActiveUnit(app, owner);
    await app.open("/jobs");
    await page.getByTestId("job-create").click();
    const title = `Back role ${randomUUID().slice(0, 8)}`;
    await page.getByTestId("field-job-create-title").fill(title);
    await page.getByTestId("job-create-submit").click();
    await page.getByTestId("field-job-title").fill(`${title} edited`);
    const back = page.getByTestId("job-back");
    const stay = page.getByTestId("job-leave-stay");
    const blur = () => page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    // A click that does not focus its button, as in Safari.
    await blur();
    await back.dispatchEvent("click");
    await stay.click();
    await expect(back).toBeFocused();

    await blur();
    await page.goBack();
    await stay.click();
    await expect(page.getByTestId("job-leave")).toHaveCount(0);
    await expect(page.getByTestId("job-heading").locator("xpath=ancestor::h1")).toBeFocused();
  } finally {
    await owner.dispose();
  }
});

// Safari does not focus a button on click. `dispatchEvent` clicks without focusing in the same way.
async function closesBackToItsButton(page: Page, button: Locator, dialog: Locator) {
  await page.setViewportSize({ width: 1280, height: 240 });
  await button.evaluate((element) => {
    (document.activeElement as HTMLElement | null)?.blur();
    window.scrollBy(0, element.getBoundingClientRect().top - 8);
  });
  const scrolled = await page.evaluate(() => window.scrollY);
  expect(scrolled, "the page is scrolled").toBeGreaterThan(0);
  await button.dispatchEvent("click");
  await expect(dialog).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  await expect(button).toBeFocused();
  expect(await page.evaluate(() => window.scrollY)).toBe(scrolled);
}

test("a button that a click did not focus gets focus back from its dialog", async ({ app, page, account }) => {
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    await app.signIn();
    await createActiveUnit(app, owner);
    await app.open("/jobs");
    // Opened by state.
    await closesBackToItsButton(page, page.getByTestId("job-create"), page.getByTestId("job-create-dialog"));
  } finally {
    await owner.dispose();
  }
});

test("a dialog trigger that a click did not focus gets focus back", async ({ app, page, account }) => {
  await signInToPortal(app, account);
  await page.getByTestId("privacy-erase-open").click();
  // Opened by a Radix trigger.
  await closesBackToItsButton(page, page.getByTestId("privacy-erase-start"), page.getByTestId("privacy-erase-dialog"));
});

test("focus goes to the sent application's receipt and to the column a card moved to", async ({
  app,
  account,
  browser,
}, testInfo) => {
  test.setTimeout(180_000);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  await app.signIn();
  const unit = await createActiveUnit(app, owner);
  const job = await createOpenJob(app, unit, "Focus Engineer");
  const path = await publishSite(app, unit);
  const email = uniqueEmail(account, "focus");
  const visitor = await visitorOnPhone(browser, app, testInfo);
  try {
    const { page } = visitor;
    await page.goto(path);
    await page.getByRole("link", { name: job.title }).click();
    await fastApply(page, app, { name: "Focus Candidate", contact: { email } });
    await expect(page.getByTestId("apply-receipt-title")).toBeFocused();
    await confirmByEmail(page, app, email, 1);

    await app.open(`/jobs/${job.id}/pipeline`);
    for (const bulk of [false, true]) {
      const board = app.page;
      const card = board.getByTestId(/^pipeline-card-/);
      await expect(card).toHaveCount(1);
      const id = ((await card.getAttribute("data-testid")) ?? "").replace("pipeline-card-", "");
      if (bulk) await board.getByTestId(`pipeline-select-${id}`).check();
      const trigger = board.getByTestId(bulk ? "pipeline-bulk-move" : `pipeline-move-${id}`);
      await expect(trigger).toBeEnabled();
      await trigger.focus();
      await board.keyboard.press("Enter");
      const item = board.getByRole("menuitem").first();
      await expect(item).toBeFocused();
      const moved = board.waitForResponse((response) => response.request().method() === "POST");
      await board.keyboard.press("Enter");
      expect((await moved).ok()).toBe(true);
      await expect(board.locator('[data-testid^="pipeline-column-heading-"]:focus')).toHaveCount(1);
    }
  } finally {
    await visitor.close();
    await owner.dispose();
  }
});
