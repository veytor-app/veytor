// The import pages against the committed contract fixtures, until the handlers are served and
// `import-preview.spec.ts` proves the journey against them.
import { expect, type Page, test } from "@playwright/test";

import type { AppOptions } from "./support/app-test";
import { importIds as ids, useImportFixture } from "./support/imports";
import { chooseLocale } from "./support/locale";
import { translate } from "./support/locale-bundles";

const scenario = test.extend<AppOptions>({
  appLocale: ["en-US", { option: true }],
  appTheme: ["light", { option: true }],
});

async function open(page: Page, appLocale: AppOptions["appLocale"], path: string) {
  await page.goto(path);
  if (appLocale !== "en-US") {
    await chooseLocale(page, appLocale);
    await expect(page.locator("html")).toHaveAttribute("lang", appLocale);
  }
}

scenario("upload, map, preview and download the errors", async ({ page, appLocale }, testInfo) => {
  const t = (key: string) => translate(appLocale, key);
  const fixture = await useImportFixture(page);
  await page.setViewportSize({ width: 1280, height: 720 });
  await open(page, appLocale, "/candidates/import/new");

  await page.getByTestId("import-file").setInputFiles({
    name: "talent.txt",
    mimeType: "text/plain",
    buffer: Buffer.from("x"),
  });
  await expect(page.getByTestId("import-upload-error")).toHaveText(t("imports.upload.wrongType"));
  await page.getByTestId("import-file").setInputFiles({
    name: "talent.csv",
    mimeType: "text/csv",
    buffer: Buffer.from("Nome completo;E-mail\nAna;ana@example.test\n"),
  });
  await expect(page).toHaveURL(new RegExp(`/candidates/import/${ids.batch}$`));

  await expect(page.getByTestId("import-step-columns")).toHaveAttribute("data-state", "current");
  await expect(page.getByTestId("import-suggested-0")).toBeVisible();
  await expect(page.getByTestId("import-delimiter")).toContainText(t("imports.parser.semicolon"));
  await page.screenshot({ path: testInfo.outputPath("columns.png"), fullPage: true });
  await page.getByTestId("import-continue").click();

  await page.getByTestId("import-job-select-0").click();
  await page.getByRole("option", { name: "Platform Engineer" }).click();
  await page.getByTestId(`import-stage-select-${ids.job}-0`).click();
  await expect(page.getByRole("option", { name: "Hired" })).toHaveCount(0);
  await page.getByRole("option", { name: "Screening" }).click();
  await page.screenshot({ path: testInfo.outputPath("values.png"), fullPage: true });
  await page.getByTestId("import-preview-submit").click();

  await expect(page.getByTestId("import-preview")).toBeVisible();
  expect(fixture.mappingWrites.at(-1)?.values).toEqual({
    job: { Engenharia: ids.job },
    stage: { [ids.job]: { Triagem: ids.stage } },
  });
  await expect(page.getByTestId("import-tile-create")).toHaveText("1");
  await expect(page.getByTestId("import-tile-noticePhone")).toHaveText("1");
  await expect(page.getByTestId("import-row-5")).toContainText(t("imports.codes.candidate.key_held"));
  await expect(page.getByTestId("import-row-5").getByTestId("import-row-candidate")).toHaveCount(2);
  await expect(page.getByTestId("import-row-6")).toContainText(t("imports.codes.candidate.phone_match_unconfirmed"));
  await expect(page.getByTestId("import-row-7")).toContainText(t("imports.codes.last_activity_on.past_retention"));
  for (const line of [8, 9]) {
    const held = page.getByTestId(`import-row-${line}`);
    await expect(held.getByTestId("import-row-holder")).toHaveText(
      t("imports.preview.holderLine").replace("{{line}}", "2"),
    );
    await expect(held.getByTestId("import-row-candidate")).toHaveCount(0);
  }
  await page.screenshot({ path: testInfo.outputPath("preview.png"), fullPage: true });

  await page.getByTestId("import-tab-merge").click();
  await expect(page.getByTestId("import-row-3")).toContainText(t("imports.codes.full_name_differs"));
  await expect(page.getByTestId("import-row-2")).toHaveCount(0);

  const download = page.waitForEvent("download");
  await page.getByTestId("import-download-errors").click();
  expect((await download).suggestedFilename()).toBe(`import-${ids.batch}-errors.csv`);
  const csv = fixture.requests.find((request) => request.url().endsWith("/errors.csv"));
  expect(csv?.headers()["accept-language"]).toBe(appLocale);

  await page.getByTestId("import-cancel").click();
  await page.getByTestId("import-cancel-confirm").click();
  await expect(page.getByTestId("import-cancelled")).toBeVisible();
});

scenario("a mapping without a name or a key says what to do", async ({ page, appLocale }) => {
  const fixture = await useImportFixture(page, { suggested_mapping: {} });
  await open(page, appLocale, `/candidates/import/${ids.batch}`);
  await page.getByTestId("import-continue").click();
  await expect(page.getByTestId("import-problem-mapping.identity_key_required")).toBeVisible();
  await expect(page.getByTestId("import-problem-mapping.name_required")).toBeVisible();
  expect(fixture.mappingWrites).toEqual([]);
});
