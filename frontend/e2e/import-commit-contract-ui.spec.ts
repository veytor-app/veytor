// The confirmation, progress, result and history pages against the committed contract fixtures,
// for the answers the served journey in `import-commit.spec.ts` cannot produce on demand.
import { expect, type Page, test } from "@playwright/test";

import type { AppOptions } from "./support/app-test";
import { finishCommit, importIds as ids, previewedBatch, useImportFixture } from "./support/imports";
import { chooseLocale } from "./support/locale";
import { translate } from "./support/locale-bundles";

const scenario = test.extend<AppOptions>({
  appLocale: ["en-US", { option: true }],
  appTheme: ["light", { option: true }],
});

const batchPath = `/candidates/import/${ids.batch}`;

async function open(page: Page, appLocale: AppOptions["appLocale"], path: string) {
  await page.setViewportSize({ width: 1280, height: 720 });
  await page.goto(path);
  if (appLocale !== "en-US") {
    await chooseLocale(page, appLocale);
    await expect(page.locator("html")).toHaveAttribute("lang", appLocale);
  }
}

async function expectNoSidewaysScroll(page: Page) {
  const table = page.getByRole("table").locator("..");
  expect(await table.evaluate((box) => box.scrollWidth - box.clientWidth)).toBe(0);
}

async function confirmAndImport(page: Page) {
  await page.getByTestId("import-continue-commit").click();
  await page.getByTestId("import-confirmation").click();
  await page.getByTestId("import-commit").click();
}

scenario("confirm, watch the progress, read the result and the history", async ({ page, appLocale }, testInfo) => {
  const t = (key: string) => translate(appLocale, key);
  const fixture = await useImportFixture(page, previewedBatch);
  await open(page, appLocale, batchPath);

  await page.getByTestId("import-continue-commit").click();
  await expect(page.getByTestId("import-step-import")).toHaveAttribute("data-state", "current");
  await expect(page.getByTestId("import-tile-create")).toHaveText("1");
  await expect(page.getByTestId("import-tile-noticePhone")).toHaveText("1");
  await expect(page.getByTestId("import-confirm")).toContainText(t("imports.commit.confirmation"));
  await expect(page.getByTestId("import-commit")).toBeDisabled();
  await page.getByTestId("import-confirmation").click();
  await page.screenshot({ path: testInfo.outputPath("confirm.png"), fullPage: true });
  await page.getByTestId("import-commit").click();

  await expect(page.getByTestId("import-progress-count")).toContainText("3");
  // The bar is styled here: left native, the style reset makes the browser paint its own colors.
  await expect(page.getByTestId("import-progress").locator("progress")).toHaveCSS("appearance", "none");
  expect(fixture.commits).toEqual([{ expected_preview_revision: 1, confirmation_version: 1 }]);
  await page.screenshot({ path: testInfo.outputPath("progress.png"), fullPage: true });
  finishCommit(fixture);

  await expect(page.getByTestId("import-result")).toHaveAttribute("data-status", "completed");
  await expect(page.getByTestId("import-result-title")).toBeFocused();
  await expect(page.getByTestId("import-tile-created")).toHaveText("1");
  await expect(page.getByTestId("import-file-deleted")).toBeVisible();
  await expect(page.getByTestId("import-row-2").getByTestId("import-row-candidate")).toHaveAttribute(
    "href",
    `/candidates/${ids.candidate}`,
  );
  // Each row with a job links to its board under its own name; a row without one has no link.
  for (const line of [2, 3]) {
    const board = page.getByRole("link", { name: t("imports.result.openBoardLine").replace("{{line}}", String(line)) });
    await expect(board).toHaveAttribute("href", `/jobs/${ids.job}/pipeline`);
  }
  await expect(page.getByTestId("import-row-5").getByTestId("import-row-board")).toHaveCount(0);
  await page.screenshot({ path: testInfo.outputPath("result.png"), fullPage: true });
  await page.getByTestId("import-tab-changed").click();
  await expect(page.getByTestId("import-row-5")).toContainText(t("imports.codes.row.preview_changed"));
  await expect(page.getByTestId("import-row-2")).toHaveCount(0);

  await page.getByTestId("import-history-link").click();
  const row = page.getByTestId(`import-history-row-${ids.batch}`);
  await expect(row.getByTestId("import-history-status")).toHaveText(t("imports.history.statuses.completed"));
  await expect(row).toContainText(t("imports.history.you"));
  await expect(row.getByTestId("import-download-errors")).toBeVisible();
  await expect(row.getByTestId("import-history-open")).toHaveAccessibleName(ids.batch);
  await expect(row.getByTestId("import-history-open")).toHaveText(ids.batch.slice(-8));
  // The finish time is on the fixture: the date carries it, in any time zone.
  await expect(row).toContainText(/\d{1,2}:\d{2}/);
  await expectNoSidewaysScroll(page);
  for (const action of ["import-cancel", "import-stop", "import-continue"]) {
    await expect(row.getByTestId(action)).toHaveCount(0);
  }
  await page.screenshot({ path: testInfo.outputPath("history.png"), fullPage: true });
});

scenario("a lost answer of a started commit shows the progress, not a failure", async ({ page, appLocale }) => {
  const fixture = await useImportFixture(page, previewedBatch);
  fixture.commitAnswers.push("lost-after");
  await open(page, appLocale, batchPath);
  await confirmAndImport(page);
  await expect(page.getByTestId("import-progress")).toBeVisible();
  await expect(page.getByTestId("import-commit-error")).toHaveCount(0);
});

scenario("a lost commit that did not start can be sent again", async ({ page, appLocale }) => {
  const fixture = await useImportFixture(page, previewedBatch);
  fixture.commitAnswers.push("lost-before");
  await open(page, appLocale, batchPath);
  await confirmAndImport(page);
  await expect(page.getByTestId("import-commit-lost")).toHaveText(translate(appLocale, "imports.commit.notStarted"));
  await expect(page.getByTestId("import-commit-error")).toHaveCount(0);
  await page.getByTestId("import-commit").click();
  await expect(page.getByTestId("import-progress")).toBeVisible();
  expect(fixture.commits).toHaveLength(2);
});

scenario("another running import is named", async ({ page, appLocale }) => {
  const fixture = await useImportFixture(page, previewedBatch);
  fixture.commitAnswers.push("other-running");
  await open(page, appLocale, batchPath);
  await confirmAndImport(page);
  await expect(page.getByTestId("import-commit-error")).toContainText(
    translate(appLocale, "imports.commit.inProgress"),
  );
  await expect(page.getByTestId("import-running-batch")).toHaveAttribute(
    "href",
    `/candidates/import/${ids.otherBatch}`,
  );
});

scenario("stop asks first, and the written rows stay in the result", async ({ page, appLocale }) => {
  const fixture = await useImportFixture(page, previewedBatch);
  await open(page, appLocale, batchPath);
  await confirmAndImport(page);
  await page.getByTestId("import-stop").click();
  await page.getByTestId("import-stop-confirm").click();
  await expect(page.getByTestId("import-stop")).toHaveCount(0);
  await expect(page.getByTestId("import-progress-stopping")).toHaveText(
    translate(appLocale, "imports.progress.stopping"),
  );
  finishCommit(fixture, "cancelled");
  await expect(page.getByTestId("import-result")).toHaveAttribute("data-status", "cancelled");
  await expect(page.getByTestId("import-tile-created")).toHaveText("1");
  await page.getByTestId("import-history-link").click();
  await expect(page.getByTestId("import-history-status")).toHaveText(
    translate(appLocale, "imports.history.statuses.stopped"),
  );
});

scenario("a preview with nobody to write offers no import and says why", async ({ page, appLocale }, testInfo) => {
  const preview = previewedBatch.summary?.preview;
  if (!preview) throw new Error("the fixture has no preview");
  await useImportFixture(page, { ...previewedBatch, summary: { preview: { ...preview, create: 0, merge: 0 } } });
  await open(page, appLocale, batchPath);
  await expect(page.getByTestId("import-nothing-to-commit")).toHaveText(
    translate(appLocale, "imports.preview.nothingToImport"),
  );
  await expect(page.getByTestId("import-continue-commit")).toHaveCount(0);
  await page.screenshot({ path: testInfo.outputPath("nothing.png"), fullPage: true });

  await page.getByTestId("import-history-link").click();
  await expect(page.getByTestId("import-history-nothing")).toHaveText(
    translate(appLocale, "imports.history.nothingToImport"),
  );
  await expect(page.getByTestId("import-continue")).toHaveText(translate(appLocale, "imports.history.continue"));
  await expectNoSidewaysScroll(page);
});

scenario("the history fits every action of a batch at 1280 px", async ({ page, appLocale }) => {
  await useImportFixture(page, previewedBatch);
  await open(page, appLocale, "/candidates/import");
  await expect(page.getByTestId("import-cancel")).toBeVisible();
  await expectNoSidewaysScroll(page);
});

scenario("the pages offer only the actions the batch lists", async ({ page, appLocale }) => {
  await useImportFixture(page, { ...previewedBatch, available_actions: [] });
  await open(page, appLocale, batchPath);
  await expect(page.getByTestId("import-preview")).toBeVisible();
  for (const action of ["import-continue-commit", "import-cancel", "import-edit-mapping", "import-download-errors"]) {
    await expect(page.getByTestId(action)).toHaveCount(0);
  }
});
