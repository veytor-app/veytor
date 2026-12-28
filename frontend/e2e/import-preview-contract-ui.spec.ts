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
  await expect(page.getByTestId("import-step-heading")).toBeFocused();
  await expect(page.getByTestId("import-suggested-0")).toBeVisible();
  await expect(page.getByTestId("import-delimiter")).toContainText(t("imports.parser.semicolon"));
  await page.screenshot({ path: testInfo.outputPath("columns.png"), fullPage: true });
  await page.getByTestId("import-continue").click();
  // The button went away with its step: focus is on the new step's heading.
  await expect(page.getByTestId("import-step-heading")).toBeFocused();
  await page.getByTestId("import-back-columns").click();
  await expect(page.getByTestId("import-step-heading")).toHaveText(t("imports.stepper.columns"));
  await expect(page.getByTestId("import-step-heading")).toBeFocused();
  await page.getByTestId("import-continue").click();

  await page.getByTestId("import-job-select-0").click();
  await page.getByRole("option", { name: "Platform Engineer" }).click();
  await page.getByTestId(`import-stage-select-${ids.job}-0`).click();
  await expect(page.getByRole("option", { name: "Hired" })).toHaveCount(0);
  // A default stage has no name of its own: its key is translated.
  await page.getByRole("option", { name: t("pipeline.stages.screening") }).click();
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
  await page.getByTestId("import-continue-commit").click();
  await expect(page.getByTestId("import-step-heading")).toHaveText(t("imports.stepper.import"));
  await expect(page.getByTestId("import-step-heading")).toBeFocused();
  await page.getByTestId("import-back-to-preview").click();
  await expect(page.getByTestId("import-step-heading")).toHaveText(t("imports.stepper.preview"));
  await expect(page.getByTestId("import-step-heading")).toBeFocused();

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

const columnsOnly = { suggested_mapping: { full_name: 0, email: 1 } };

async function chooseTarget(page: Page, column: number, name: string) {
  await page.getByTestId(`import-target-${column}`).click();
  await page.getByRole("option", { name, exact: true }).click();
}

async function switchUnit(page: Page, unitId: string) {
  await page.getByTestId("business-unit-switcher-trigger").click();
  await page.getByTestId(`business-unit-option-${unitId}`).click();
}

/** Holds the upload's answer until `release`. */
async function holdUpload(page: Page) {
  let release = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  // biome-ignore lint/correctness/useHookAtTopLevel: This is a Playwright HTTP fixture, not a React hook.
  const fixture = await useImportFixture(page, {}, { secondUnit: true });
  await page.route(`**/v1/business-units/${ids.businessUnit}/imports`, async (route) => {
    await held;
    await route.fulfill({ status: 201, json: fixture.batch });
  });
  const upload = async () => {
    await page.getByTestId("import-file").setInputFiles({
      name: "talent.csv",
      mimeType: "text/csv",
      buffer: Buffer.from("Nome completo;E-mail\nAna;ana@example.test\n"),
    });
    await expect(page.getByTestId("import-upload-progress")).toBeVisible();
  };
  const answer = async () => {
    const response = page.waitForResponse((candidate) => candidate.request().method() === "POST");
    release();
    await (await response).finished();
  };
  return { upload, answer };
}

scenario("a job column without values says so and goes on", async ({ page, appLocale }) => {
  await useImportFixture(page, { status: "needs_mapping" });
  await page.route(`**/imports/${ids.batch}/values?*`, (route) =>
    route.fulfill({ json: { truncated: false, items: [{ value: "", rows: 8, first_line: 2 }] } }),
  );
  await open(page, appLocale, `/candidates/import/${ids.batch}`);
  await page.getByTestId("import-continue").click();
  await expect(page.getByTestId("import-values-empty")).toHaveText(translate(appLocale, "imports.values.empty"));
  await expect(page.getByTestId("import-job-values")).toHaveCount(0);
  await page.getByTestId("import-preview-submit").click();
  await expect(page.getByTestId("import-preview")).toBeVisible();
});

scenario("a late upload answer does not pull the user back", async ({ page, appLocale }) => {
  const { upload, answer } = await holdUpload(page);
  await open(page, appLocale, "/candidates/import/new");
  await upload();
  await page.getByTestId("import-history-link").click();
  await expect(page.getByTestId("page-import-history")).toBeVisible();
  await answer();
  await page.getByTestId("import-new").click();
  await expect(page).toHaveURL(/\/candidates\/import\/new$/);
});

scenario("a late upload answer of another unit leaves the user there", async ({ page, appLocale }) => {
  const { upload, answer } = await holdUpload(page);
  await open(page, appLocale, "/candidates/import/new");
  await upload();
  await switchUnit(page, ids.otherBusinessUnit);
  await expect(page.getByTestId("import-upload-progress")).toHaveCount(0);
  await answer();
  await expect(page.getByTestId("import-dropzone")).toBeVisible();
  await expect(page).toHaveURL(/\/candidates\/import\/new$/);
});

for (const columnsChanged of [false, true]) {
  const name = columnsChanged ? "a file read again with other columns" : "a revision conflict";
  scenario(`${name} keeps the message${columnsChanged ? "" : " and the choices"}`, async ({ page, appLocale }) => {
    const t = (key: string) => translate(appLocale, key);
    const fixture = await useImportFixture(page, columnsOnly);
    const revisions: number[] = [];
    await page.route(`**/imports/${ids.batch}/mapping`, (route) => {
      revisions.push(
        (route.request().postDataJSON() as { expected_mapping_revision: number }).expected_mapping_revision,
      );
      if (revisions.length > 1) return route.fallback();
      // Another session got there first.
      fixture.batch = {
        ...fixture.batch,
        mapping_revision: 5,
        preview_revision: 4,
        status: "previewed",
        available_actions: ["edit_mapping", "cancel"],
        ...(columnsChanged ? { columns: [{ label: "Nome", samples: [] }], suggested_mapping: { full_name: 0 } } : {}),
      };
      return route.fulfill({
        status: 409,
        contentType: "application/problem+json",
        json: { type: "urn:talvoro:problem:import-state-conflict", title: "Conflict", status: 409 },
      });
    });
    await open(page, appLocale, `/candidates/import/${ids.batch}`);
    await chooseTarget(page, 2, t("imports.targets.phone"));
    await page.getByTestId("import-continue").click();

    await expect(page.getByTestId("import-mapping-failure")).toHaveText(t("imports.mapping.conflict"));
    if (columnsChanged) {
      await expect(page.getByTestId("import-column-1")).toHaveCount(0);
      await expect(page.getByTestId("import-target-0")).toContainText(t("imports.targets.full_name"));
      return;
    }
    await expect(page.getByTestId("import-target-2")).toContainText(t("imports.targets.phone"));
    await page.getByTestId("import-continue").click();
    await expect(page.getByTestId("import-preview")).toBeVisible();
    expect(revisions).toEqual([0, 5]);
    expect(fixture.mappingWrites.at(-1)?.fields).toEqual({ full_name: 0, email: 1, phone: 2 });
  });
}

scenario("unsaved mapping choices are asked about, saved ones are not", async ({ page, appLocale }) => {
  const t = (key: string) => translate(appLocale, key);
  await useImportFixture(page, columnsOnly, { secondUnit: true });
  await open(page, appLocale, `/candidates/import/${ids.batch}`);
  const question = page.getByTestId("import-leave");
  await chooseTarget(page, 2, t("imports.targets.phone"));

  await page.getByTestId("import-history-link").click();
  await expect(question).toContainText(t("imports.mapping.leave.title"));
  await page.getByTestId("import-leave-stay").click();
  await expect(page.getByTestId("import-target-2")).toContainText(t("imports.targets.phone"));

  await switchUnit(page, ids.otherBusinessUnit);
  await expect(question).toBeVisible();
  await page.getByTestId("import-leave-stay").click();
  await expect(page.getByTestId("import-target-2")).toContainText(t("imports.targets.phone"));

  await page.getByTestId("import-continue").click();
  await expect(page.getByTestId("import-preview")).toBeVisible();
  await page.getByTestId("import-history-link").click();
  await expect(page.getByTestId("page-import-history")).toBeVisible();
  await expect(question).toHaveCount(0);
});
