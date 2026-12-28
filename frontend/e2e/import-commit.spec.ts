// Commit, completion and re-import against the served API and its worker (migration importer spec
// §9 S4, criterion 5).

import type { components } from "../src/lib/api-types.gen";
import { expect, test } from "./support/app-test";
import { createActiveUnit, createOpenJob } from "./support/career-journey";
import { OwnerApi, uniqueEmail } from "./support/team-api";
import { randomUUID } from "node:crypto";

type Schema = components["schemas"];

/** The worker reads, checks and writes the file behind each of these waits. */
const WORKER = { timeout: 60_000 };

test("import a spreadsheet, find its people on the board and import it again", async ({
  app,
  page,
  account,
}, testInfo) => {
  test.setTimeout(180_000);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    await app.signIn();
    const unit = await createActiveUnit(app, owner);
    const suffix = randomUUID().slice(0, 8);
    const job = await createOpenJob(app, unit, `Importer ${suffix}`);

    const api = (path: string) => new URL(`v1/business-units/${unit}/${path}`, app.monitor.apiBase).toString();
    const listed: Schema["PipelineStages"] = await (await page.request.get(api(`jobs/${job.id}/stages`))).json();
    const active = listed.items.filter((stage) => stage.category === "active");
    // Not the first stage, which a row without a stage would get anyway.
    const stage = active[1];
    if (!stage) throw new Error("the job has fewer than two active stages");

    const stored = { full_name: `Stored Person ${suffix}`, email: uniqueEmail(account, "stored") };
    const added = `New Person ${suffix}`;
    const created = await page.request.post(api("candidates"), {
      headers: { Origin: app.monitor.appOrigin },
      data: stored satisfies Schema["CreateCandidate"],
    });
    expect(created.status(), "create the stored candidate").toBe(201);

    const file = {
      name: "talent.csv",
      mimeType: "text/csv",
      buffer: Buffer.from(
        [
          "Full name,Email,Job,Stage",
          `${added},${uniqueEmail(account, "new")},${job.title},Interview stage`,
          `${stored.full_name},${stored.email},${job.title},Interview stage`,
          "",
        ].join("\n"),
      ),
    };

    /** Uploads the file and maps it the same way each time, up to its preview. */
    const upload = async () => {
      await app.open("/candidates");
      await page.getByTestId("candidates-import").click();
      await page.getByTestId("import-file").setInputFiles(file);
      await expect(page.getByTestId("import-columns")).toBeVisible(WORKER);
      for (const [index, target] of ["full_name", "email", "job", "stage"].entries()) {
        await page.getByTestId(`import-target-${index}`).click();
        await page.getByRole("option", { name: app.t(`imports.targets.${target}`), exact: true }).click();
      }
      await page.getByTestId("import-continue").click();
      await page.getByTestId("import-job-select-0").click();
      await page.getByRole("option", { name: job.title }).click();
      await page.getByTestId(`import-stage-select-${job.id}-0`).click();
      const stageLabel = stage.name ?? app.t(`pipeline.stages.${stage.default_key}`);
      await page.getByRole("option", { name: stageLabel, exact: true }).click();
      await page.getByTestId("import-preview-submit").click();
      await expect(page.getByTestId("import-preview")).toBeVisible(WORKER);
    };

    await upload();
    await expect(page.getByTestId("import-tile-create")).toHaveText("1");
    await expect(page.getByTestId("import-tile-merge")).toHaveText("1");
    await page.getByTestId("import-continue-commit").click();
    await expect(page.getByTestId("import-commit")).toBeDisabled();
    await page.getByTestId("import-confirmation").click();
    await page.screenshot({ path: testInfo.outputPath("confirm.png"), fullPage: true });
    await page.getByTestId("import-commit").click();

    await expect(page.getByTestId("import-result")).toHaveAttribute("data-status", "completed", WORKER);
    await expect(page.getByTestId("import-tile-created")).toHaveText("1");
    await expect(page.getByTestId("import-tile-merged")).toHaveText("1");
    await expect(page.getByTestId("import-tile-applications")).toHaveText("2");
    await page.screenshot({ path: testInfo.outputPath("result.png"), fullPage: true });

    // Line 2 is the new candidate; line 3 the stored one, with its new application.
    await expect(page.getByTestId("import-row-2").getByTestId("import-row-candidate")).toBeVisible();
    await page.getByTestId("import-row-2").getByTestId("import-row-board").click();
    const column = page.getByTestId(`pipeline-column-${stage.id}`);
    await expect(column).toContainText(added);
    await expect(column).toContainText(stored.full_name);
    await page.screenshot({ path: testInfo.outputPath("board.png"), fullPage: true });

    await upload();
    await expect(page.getByTestId("import-tile-create")).toHaveText("0");
    await expect(page.getByTestId("import-tile-merge")).toHaveText("0");
    await expect(page.getByTestId("import-continue-commit")).toHaveCount(0);
    await page.screenshot({ path: testInfo.outputPath("again.png"), fullPage: true });
  } finally {
    await owner.dispose();
  }
});
