import { expect, test } from "./support/app-test";
import { createActiveUnit, createOpenJob } from "./support/career-journey";
import { OwnerApi, signInAs } from "./support/team-api";
import { randomUUID } from "node:crypto";

test("recruiters manage templates and the job's ideal DISC profile", async ({ app, page, account }) => {
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    const unit = await createActiveUnit(app, owner);
    const job = await createOpenJob(app, unit, "Software engineer");
    const recruiter = await owner.createUser("recruiter", "member", [{ business_unit_id: unit, role: "recruiter" }]);
    const interviewer = await owner.createUser("interviewer", "member", [
      { business_unit_id: unit, role: "interviewer" },
    ]);
    await signInAs(page, app.monitor.appOrigin, recruiter);
    await app.open("/settings/assessments");
    const control = (id: string) => page.getByTestId(id);
    const choose = async (id: string, value: string) => {
      await control(id).click();
      await control(`${id}-${value}`).click();
    };
    const title = `Technical ${randomUUID()}`;
    const row = (name: string) => page.getByTestId(/^template-row-/).filter({ hasText: name });
    const save = async (name: string) => {
      await control("template-save").click();
      await expect(control("template-editor")).toBeHidden();
      await expect(row(name)).toBeVisible();
    };
    await control("template-new").click();
    await choose("template-kind", "technical");
    await control("template-title").fill(title);
    await control("template-minutes").fill("30");
    for (let index = 0; index < 3; index++) {
      if (index) await control("template-add-question").click();
      const prefix = `question-${index}`;
      if (index === 1) await choose(`${prefix}-type`, "multiple_choice");
      if (index === 2) await choose(`${prefix}-type`, "free_text");
      await control(`${prefix}-prompt`).fill(`Explain the result of example ${index + 1}.`);
      if (index === 2) continue;
      await control(`${prefix}-points`).fill("10");
      await control(`${prefix}-option-0`).fill("One");
      await control(`${prefix}-option-1`).fill("Two");
      await control(`${prefix}-option-0-answer`).check();
      if (index === 1) await control(`${prefix}-option-1-answer`).check();
    }
    await control("question-1-up").press("Enter");
    await expect(control("question-0-prompt")).toHaveValue("Explain the result of example 2.");
    await save(title);
    await expect(row(title).getByRole("cell").nth(2)).toHaveText("30");
    await expect(row(title).getByRole("cell").nth(3)).toHaveText("3");

    await control("template-new").click();
    await control("template-title").fill("Availability");
    await control("question-0-knockout").check();
    const blocked = "Olá 🧩 Are you pregnant?";
    await control("question-0-prompt").fill(blocked);
    await control("question-0-option-0").fill("Yes");
    await control("question-0-option-1").fill("No");
    await control("question-0-option-1-answer").check();
    const url = new URL(`v1/business-units/${unit}/assessment-templates`, app.monitor.apiBase).toString();
    app.monitor.expectErrorResponse({ url, status: 422 });
    const refusal = page.waitForResponse((response) => response.url() === url && response.status() === 422);
    await control("template-save").click();
    expect(await (await refusal).json()).toMatchObject({
      errors: [
        { pointer: "/questions/0/prompt", code: "assessment.compliance.generic.knockout.pregnancy", start: 7, end: 23 },
      ],
    });
    await expect(control("template-error")).toBeVisible();
    await expect(control("question-0-prompt")).toHaveValue(blocked);
    await expect(page.locator("#question-0-prompt-feedback mark")).toHaveText("Are you pregnant");
    await control("question-0-prompt").fill("Can you work on weekends?");
    await save("Availability");

    await control("template-new").click();
    await choose("template-kind", "disc");
    await control("template-title").fill("DISC");
    await expect(control("disc-instrument").getByRole("listitem")).toHaveCount(120);
    await expect(control("disc-instrument")).toContainText(app.t("assessments.disc.v1.b01s1"));
    await save("DISC");
    await row("DISC").getByRole("button").click();
    await control("template-title").fill("DISC revised");
    await save("DISC revised");
    await choose("templates-kind", "technical");
    await expect(row("Availability")).toHaveCount(0);
    await row(title).getByRole("button").click();
    await control("template-archive").click();
    await control("template-confirm-archive").click();
    await expect(control("template-editor")).toBeHidden();
    await expect(row(title)).toHaveCount(0);
    await control("templates-archived").check();
    await expect(row(title)).toContainText(app.t("assessments.archived"));

    await page.goto(`/jobs/${job.id}`);
    await control("ideal-disc-edit").click();
    await control("ideal-disc-d").fill("3");
    await expect(control("disc-value-0-d")).toHaveText("50.00%");
    await control("ideal-disc-save").click();
    await expect(control("ideal-disc-edit")).toBeVisible();
    await expect(page.getByTestId(/^disc-polygon-/)).toHaveCount(1);
    const polygon = control("disc-polygon-0");
    for (const [axis, value] of Object.entries({ d: 5000, i: 1667, s: 1667, c: 1666 })) {
      await expect(control(`disc-value-0-${axis}`)).toHaveText(`${(value / 100).toFixed(2)}%`);
      await expect(polygon).toHaveAttribute(`data-${axis}`, String(value));
    }
    await expect(polygon).toHaveAttribute("points", "120,70 136.67,120 120,136.67 103.34,120");
    await control("ideal-disc-edit").click();
    await control("ideal-disc-clear").click();
    await expect(control("disc-radar")).toHaveCount(0);

    await signInAs(page, app.monitor.appOrigin, interviewer);
    await page.goto("/settings/calendar");
    await expect(control("settings-subnav")).toBeVisible();
    await expect(control("nav-settings-assessments")).toHaveCount(0);
  } finally {
    await owner.dispose();
  }
});
