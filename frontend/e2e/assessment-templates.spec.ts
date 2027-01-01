import type { components } from "../src/lib/api-types.gen";
import { expect, test } from "./support/app-test";
import { createActiveUnit, createOpenJob } from "./support/career-journey";
import { OwnerApi, signInAs } from "./support/team-api";
import { randomUUID } from "node:crypto";

test("recruiters manage templates and the job's ideal DISC profile", async ({
  app,
  page,
  account,
  browser,
  appTheme,
}, info) => {
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  try {
    const unit = await createActiveUnit(app, owner);
    const job = await createOpenJob(app, unit, "Software engineer");
    const recruiter = await owner.createUser("recruiter", "member", [{ business_unit_id: unit, role: "recruiter" }]);
    const peer = await owner.createUser("peer", "member", [{ business_unit_id: unit, role: "recruiter" }]);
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

    const second = await browser.newContext({ baseURL: app.monitor.appOrigin, colorScheme: appTheme });
    try {
      const other = await second.newPage();
      await signInAs(other, app.monitor.appOrigin, peer);
      await other.goto("/settings/assessments");
      await other
        .getByTestId(/^template-row-/)
        .filter({ hasText: title })
        .getByRole("button")
        .click();
      await row(title).getByRole("button").click();
      await expect(control("template-save")).toBeDisabled();
      await other.getByTestId("question-1-option-1-answer").check();
      await other.getByTestId("template-save").click();
      await expect(other.getByTestId("template-editor")).toBeHidden();
      const renamed = `${title} revised`;
      await control("template-title").fill(renamed);
      const patch = page.waitForRequest(
        (request) => request.method() === "PATCH" && request.url().includes("/assessment-templates/"),
      );
      await save(renamed);
      expect((await patch).postDataJSON()).toEqual({ title: renamed });
      await row(renamed).getByRole("button").click();
      await expect(control("question-1-option-1-answer")).toBeChecked();
      await expect(control("question-1-option-0-answer")).not.toBeChecked();
      await control("template-close").click();
    } finally {
      await second.close();
    }

    await control("template-new").click();
    await control("template-title").fill("Availability");
    await control("question-0-knockout").check();
    const blocked = "  \uFEFFHi! 🧩 Are you pregnant?\uFEFF  ";
    await control("question-0-prompt").fill(blocked);
    await control("question-0-option-0").fill("  🧩 Are you pregnant?");
    await control("question-0-option-1").fill("No");
    await control("question-0-option-1-answer").check();
    const url = new URL(`v1/business-units/${unit}/assessment-templates`, app.monitor.apiBase).toString();
    app.monitor.expectErrorResponse({ url, status: 422 });
    const refusal = page.waitForResponse((response) => response.url() === url && response.status() === 422);
    await control("template-save").click();
    expect(await (await refusal).json()).toMatchObject({
      errors: [
        {
          pointer: "/questions/0/prompt",
          code: "assessment.compliance.generic.knockout.pregnancy",
          start: 10,
          end: 26,
        },
        {
          pointer: "/questions/0/options/0/label",
          code: "assessment.compliance.generic.knockout.pregnancy",
          start: 5,
          end: 21,
        },
      ],
    });
    await expect(control("template-error")).toBeVisible();
    await expect(control("question-0-prompt")).toHaveValue(blocked);
    await expect(page.locator("#question-0-prompt-feedback mark")).toHaveText("Are you pregnant");
    await expect(page.locator("#question-0-option-0-feedback mark")).toHaveText("Are you pregnant");
    await control("template-title").fill("Availability revised");
    await expect(page.locator("#question-0-prompt-feedback mark")).toHaveText("Are you pregnant");
    await control("template-title").fill("Availability");
    await control("template-add-question").click();
    await control("question-0-down").click();
    for (const field of ["prompt", "option-0"]) {
      await expect(page.locator(`#question-0-${field}-feedback mark`)).toHaveCount(0);
      await expect(page.locator(`#question-1-${field}-feedback mark`)).toHaveText("Are you pregnant");
    }
    await control("question-0-remove").click();
    await control("question-0-prompt").fill("Can you work on weekends?");
    await control("question-0-option-0").fill("Yes");
    await save("Availability");

    await control("template-new").click();
    await choose("template-language", "en-US");
    await control("template-title").fill("Eligibility");
    await control("question-0-prompt").fill("Are you at least 18 years old?");
    await control("question-0-option-0").fill("Yes");
    await control("question-0-option-1").fill("No");
    await control("question-0-knockout").check();
    await control("question-0-option-1-answer").check();
    const warning = page.waitForResponse(
      (response) => response.url() === url && response.request().method() === "POST",
    );
    await control("template-save").click();
    const created = await warning;
    expect(created.status()).toBe(201);
    const { id, compliance }: components["schemas"]["AssessmentTemplateBody"] = await created.json();
    const finding = compliance.findings.find((item) => item.rule_id === "generic.knockout.age_bound");
    if (!finding?.excerpt) throw new Error("Missing age warning or highlighted text");
    expect(finding.legal_reference).toBeTruthy();
    const feedback = (index: number) => page.locator(`#question-${index}-prompt-feedback`);
    await expect(feedback(0)).toContainText(finding.legal_reference);
    await control("template-title").fill("");
    const templateUrl = `${url}/${id}`;
    app.monitor.expectErrorResponse({ url: templateUrl, status: 422 });
    await control("template-save").click();
    await expect(page.locator("#template-title-feedback")).toContainText(app.t("assessments.errors.title_length"));
    await expect(feedback(0)).toContainText(finding.legal_reference);
    await expect(feedback(0).locator("mark").filter({ hasText: finding.excerpt })).toHaveCount(1);
    await control("template-title").fill("Eligibility revised");
    await control("template-add-question").click();
    await control("question-0-down").click();
    await expect(feedback(1)).toContainText(finding.legal_reference);
    await expect(feedback(1).locator("mark").filter({ hasText: finding.excerpt })).toHaveCount(1);
    await expect(feedback(0).locator("mark")).toHaveCount(0);
    await control("template-close").click();

    await control("template-new").click();
    await choose("template-kind", "disc");
    await control("template-title").fill("DISC");
    await expect(control("disc-instrument").getByRole("listitem")).toHaveCount(120);
    await expect(control("disc-instrument")).toContainText(app.t("assessments.disc.v1.b01s1"));
    const dropAfterCommit = async (endpoint: string, method: string) => {
      app.monitor.expectFailedRequest(endpoint);
      await page.route(
        endpoint,
        async (route) => {
          if (route.request().method() !== method) return route.fallback();
          const response = await route.fetch();
          expect(response.ok()).toBe(true);
          await route.abort("connectionreset");
        },
        { times: 1 },
      );
    };
    await dropAfterCommit(url, "POST");
    await control("template-save").click();
    await expect(control("template-error")).toHaveText(app.t("assessments.templateUnconfirmed"));
    await expect(control("template-save")).toHaveCount(0);
    await control("template-close").click();
    await expect(row("DISC")).toHaveCount(1);
    await page.screenshot({ path: info.outputPath("assessment-library.png") });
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
    const profile = new URL(
      `v1/business-units/${unit}/jobs/${job.id}/ideal-disc-profile`,
      app.monitor.apiBase,
    ).toString();
    // Return a different valid vector to distinguish the server answer from the preview.
    await page.route(
      profile,
      async (route) => {
        const response = await route.fetch();
        expect(response.ok()).toBe(true);
        await route.fulfill({ response, json: { d: 1000, i: 2000, s: 3000, c: 4000 } });
      },
      { times: 1 },
    );
    const expectProfile = async (vector: Record<string, number>, points: string) => {
      await expect(control("ideal-disc-edit")).toBeEnabled();
      await expect(page.getByTestId(/^disc-polygon-/)).toHaveCount(1);
      const polygon = control("disc-polygon-0");
      for (const [axis, value] of Object.entries(vector)) {
        await expect(control(`disc-value-0-${axis}`)).toHaveText(`${(value / 100).toFixed(2)}%`);
        await expect(polygon).toHaveAttribute(`data-${axis}`, String(value));
      }
      await expect(polygon).toHaveAttribute("points", points);
    };
    await control("ideal-disc-save").click();
    await expectProfile({ d: 1000, i: 2000, s: 3000, c: 4000 }, "120,110 140,120 120,150 80,120");
    await control("ideal-disc-edit").click();
    for (const [axis, weight] of Object.entries({ d: 3, i: 1, s: 1, c: 1 })) {
      await control(`ideal-disc-${axis}`).fill(String(weight));
    }
    const actualSave = page.waitForResponse(
      (response) => response.url() === profile && response.request().method() === "PUT",
    );
    await control("ideal-disc-save").click();
    const saved = await actualSave;
    expect(saved.ok()).toBe(true);
    expect(saved.request().postDataJSON()).toEqual({ d: 3, i: 1, s: 1, c: 1 });
    expect(await saved.json()).toEqual({ d: 5000, i: 1667, s: 1667, c: 1666 });
    await expectProfile({ d: 5000, i: 1667, s: 1667, c: 1666 }, "120,70 136.67,120 120,136.67 103.34,120");
    await control("ideal-disc").screenshot({ path: info.outputPath("ideal-disc.png") });

    await control("ideal-disc-edit").click();
    await control("ideal-disc-d").fill("1667");
    await control("ideal-disc-i").fill("5000");
    const jobUrl = new URL(`v1/business-units/${unit}/jobs/${job.id}`, app.monitor.apiBase).toString();
    let release: () => void = () => {};
    const paused = new Promise<void>((resolve) => {
      release = resolve;
    });
    const read = page.waitForRequest(jobUrl);
    await page.route(
      jobUrl,
      async (route) => {
        await paused;
        await route.continue();
      },
      { times: 1 },
    );
    await dropAfterCommit(profile, "PUT");
    await control("ideal-disc-save").click();
    try {
      await expect(control("ideal-disc-error")).toHaveText(app.t("assessments.profileUnconfirmed"));
      await read;
      await expect(control("ideal-disc-edit")).toBeDisabled();
      await expect(control("disc-radar")).toHaveCount(0);
    } finally {
      release();
    }
    await expectProfile({ d: 1667, i: 5000, s: 1667, c: 1666 }, "120,103.33 170,120 120,136.67 103.34,120");
    await control("ideal-disc-edit").click();
    await expect(control("ideal-disc-i")).toHaveValue("5000");
    await dropAfterCommit(profile, "DELETE");
    await control("ideal-disc-clear").click();
    await expect(control("ideal-disc-error")).toHaveText(app.t("assessments.profileUnconfirmed"));
    await expect(control("ideal-disc-edit")).toBeEnabled();
    await expect(control("disc-radar")).toHaveCount(0);

    await signInAs(page, app.monitor.appOrigin, interviewer);
    await page.goto("/settings/calendar");
    await expect(control("settings-subnav")).toBeVisible();
    await expect(control("nav-settings-assessments")).toHaveCount(0);
    const before = app.monitor.apiRequests().length;
    await page.goto("/settings/assessments");
    await expect(control("forbidden-page")).toBeVisible();
    expect(
      app.monitor
        .apiRequests()
        .slice(before)
        .filter((request) => request.includes("/assessment-templates")),
    ).toEqual([]);
  } finally {
    await owner.dispose();
  }
});
