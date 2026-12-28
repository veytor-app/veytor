// Upload, mapping and dry-run preview against the served API (migration importer spec §9 S3,
// criterion 6). The file is what a Brazilian spreadsheet exports: semicolons, Windows-1252 and
// Portuguese headers.

import type { components } from "../src/lib/api-types.gen";
import { expect, test } from "./support/app-test";
import { animationsFinished, expectLocalizedStrings, findContrastFailures } from "./support/audits";
import { OwnerApi, signInAs } from "./support/team-api";
import { randomUUID } from "node:crypto";
import { readFile } from "node:fs/promises";

type Schema = components["schemas"];

/** Step numbers, counts and the names of file formats read the same in every language. */
const SAME_IN_EVERY_LANGUAGE = ["\\d+", "CSV", "JSON", "UTF-8", "Windows-1252"];

test("import a legacy spreadsheet up to its preview and download the errors", async ({
  app,
  page,
  account,
}, testInfo) => {
  test.setTimeout(120_000);
  const suffix = randomUUID().slice(0, 8);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  const unitId = await owner.createUnit(`Import ${suffix}`);
  const recruiter = await owner.createUser("import-recruiter", "member", [
    { business_unit_id: unitId, role: "recruiter" },
  ]);
  await owner.dispose();
  await signInAs(page, app.monitor.appOrigin, recruiter);
  app.signedIn();

  const candidates = new URL(`v1/business-units/${unitId}/candidates`, app.monitor.apiBase).toString();
  const existing = [
    { full_name: "Jo\u00e3o Concei\u00e7\u00e3o", email: "joao@example.test" },
    { full_name: "M\u00e1rcia Ara\u00fajo", email: "marcia@example.test" },
    { full_name: "Lu\u00eds Sim\u00f5es", email: "luis@example.test" },
    { full_name: "In\u00eas Galv\u00e3o", phone: "+5511912340002" },
  ] satisfies Schema["CreateCandidate"][];
  for (const data of existing) {
    const created = await page.request.post(candidates, { headers: { Origin: app.monitor.appOrigin }, data });
    expect(created.status(), `create ${data.full_name}`).toBe(201);
  }

  const file = [
    "Nome completo;E-mail;Telefone;Data da \u00faltima atividade",
    // 2: a new candidate with a phone and no email.
    "Ant\u00f4nia Brand\u00e3o;;(11) 91234-0001;",
    // 3: the first stored candidate gains a phone.
    "Jo\u00e3o Concei\u00e7\u00e3o;joao@example.test;(11) 91234-0003;",
    // 4: the second stored candidate as they are.
    "M\u00e1rcia Ara\u00fajo;marcia@example.test;;",
    // 5: the third candidate's email with the fourth's phone.
    "Lu\u00eds Sim\u00f5es;luis@example.test;(11) 91234-0002;",
    // 6: only the fourth candidate's phone.
    "In\u00eas Galv\u00e3o;;(11) 91234-0002;",
    // 7: older than any retention period.
    "S\u00e9rgio Le\u00e3o;sergio@example.test;;15/03/2001",
    "",
  ].join("\r\n");

  // A row's reason names its field or key, then a colon.
  const labels = ["targets.phone", "targets.last_activity_on", "keys.email", "keys.phone"].map((key) =>
    app.t(`imports.${key}`),
  );
  const literals = new RegExp(
    `^(${[...SAME_IN_EVERY_LANGUAGE, ":", ...labels.map((label) => `${label}:`)].join("|")})$`,
  );

  /** `inactive` is the text of a disabled button, which WCAG 1.4.3 exempts from contrast. */
  const capture = async (name: string, inactive?: string) => {
    const desktop = page.viewportSize();
    await animationsFinished(page);
    await expectLocalizedStrings(page, app.locale, { literals });
    for (const width of [1440, 1280, 1024, 768, 390]) {
      await page.setViewportSize({ width, height: 720 });
      const fits = await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth);
      expect(fits, `${name} fits ${width}px`).toBe(true);
      const contrast = (await findContrastFailures(page)).filter(({ text }) => text !== inactive);
      expect(contrast, `${name} contrast at ${width}px`).toEqual([]);
      await page.screenshot({ path: testInfo.outputPath(`${name}-${width}.png`), fullPage: true });
    }
    if (desktop) await page.setViewportSize(desktop);
  };

  await app.open("/candidates");
  await page.getByTestId("candidates-import").click();
  await expect(page.getByTestId("page-import-new")).toBeVisible();
  await capture("upload");
  await page.getByTestId("import-file").setInputFiles({
    name: "talentos.csv",
    mimeType: "text/csv",
    // Every character of the file is in Latin-1, which Windows-1252 extends.
    buffer: Buffer.from(file, "latin1"),
  });

  await expect(page).toHaveURL(/\/candidates\/import\/[0-9a-f-]{36}$/);
  await expect(page.getByTestId("import-step-columns")).toHaveAttribute("data-state", "current");
  await expect(page.getByTestId("import-encoding")).toContainText("Windows-1252");
  await expect(page.getByTestId("import-delimiter")).toContainText(app.t("imports.parser.semicolon"));
  const suggestions = async () => {
    for (const [index, target] of ["full_name", "email", "phone", "last_activity_on"].entries()) {
      await expect(page.getByTestId(`import-suggested-${index}`)).toBeVisible();
      await expect(page.getByTestId(`import-target-${index}`)).toContainText(app.t(`imports.targets.${target}`));
    }
  };
  await suggestions();
  await expect(page.getByTestId("import-read-again")).toBeDisabled();
  await capture("columns", app.t("imports.parser.readAgain"));

  // A parser override alone is sent with no fields: the file is read again and nothing is refused.
  const readWith = async (delimiter: "comma" | "semicolon") => {
    await page.getByTestId("import-delimiter").click();
    await page.getByRole("option", { name: app.t(`imports.parser.${delimiter}`), exact: true }).click();
    await page.getByTestId("import-read-again").click();
  };
  await readWith("comma");
  await expect(page.getByTestId("import-column-1")).toHaveCount(0);
  await readWith("semicolon");
  await expect(page.getByTestId("import-column-3")).toBeVisible();
  await suggestions();

  // No job column, so the columns lead straight to the preview.
  await page.getByTestId("import-continue").click();
  await expect(page.getByTestId("import-preview")).toBeVisible();
  for (const [tile, count] of [
    ["create", "1"],
    ["merge", "1"],
    ["skip", "1"],
    ["error", "3"],
  ] as const) {
    await expect(page.getByTestId(`import-tile-${tile}`)).toHaveText(count);
  }
  const reason = (line: number, code: string) =>
    expect(page.getByTestId(`import-row-${line}`)).toContainText(app.t(`imports.codes.${code}`));
  await expect(page.getByTestId("import-row-2")).toContainText("Ant\u00f4nia Brand\u00e3o");
  await reason(5, "candidate.key_held");
  await expect(page.getByTestId("import-row-5").getByTestId("import-row-candidate")).toHaveCount(2);
  await reason(6, "candidate.phone_match_unconfirmed");
  await reason(7, "last_activity_on.past_retention");
  await capture("preview");

  const download = page.waitForEvent("download");
  await page.getByTestId("import-download-errors").click();
  const downloaded = await download;
  expect(downloaded.suggestedFilename()).toMatch(/^import-[0-9a-f-]{36}-errors\.csv$/);
  const csv = await readFile(await downloaded.path(), "utf8");
  for (const code of ["candidate.key_held", "candidate.phone_match_unconfirmed", "last_activity_on.past_retention"]) {
    expect(csv).toContain(code);
  }
  expect(csv).toContain("S\u00e9rgio Le\u00e3o");
});
