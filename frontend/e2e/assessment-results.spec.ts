import type { Page } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { enterpriseAccountFor } from "./support/accounts";
import { expect, test } from "./support/app-test";
import { enterpriseAppOrigin } from "./support/editions";
import { emailedAssessmentLink } from "./support/mailpit";
import { openJob } from "./support/pipeline-job";
import { OwnerApi, uniqueEmail } from "./support/team-api";
import { randomInt, randomUUID } from "node:crypto";

type Schema = components["schemas"];

async function choose(page: Page, trigger: string, option: string) {
  await page.getByTestId(trigger).click();
  await page.getByTestId(option).click();
}

for (const edition of ["CE", "EE"] as const) {
  test.describe(edition, () => {
    if (edition === "EE") {
      test.use({
        baseURL: enterpriseAppOrigin(),
        account: async ({ baseURL }, use, info) => {
          expect(baseURL).toBe(enterpriseAppOrigin());
          await use(enterpriseAccountFor(info.project.name));
        },
      });
    }
    test("stage invitations, progression, DISC results and a phone-only share", async ({
      app,
      page,
      account,
      browser,
      appTheme,
      appLocale,
    }, info) => {
      test.setTimeout(240_000);
      const origin = app.monitor.appOrigin;
      const expectedOrigin = edition === "EE" ? enterpriseAppOrigin() : new URL(info.project.use.baseURL ?? "").origin;
      expect(origin).toBe(expectedOrigin);
      const owner = await OwnerApi.signIn(origin, account);
      const errors: string[] = [];
      async function run(link: string, answer: "pass" | "fail" | "disc" | "open") {
        expect(new URL(link).origin).toBe(origin);
        const context = await browser.newContext({
          colorScheme: appTheme,
          locale: appLocale,
          recordVideo: { dir: info.outputPath(`candidate-${answer}-video`) },
        });
        try {
          const runner = await context.newPage();
          runner.on("console", (message) => {
            if (message.type() === "error") errors.push(message.text());
          });
          runner.on("pageerror", (error) => errors.push(error.message));
          await runner.goto(link);
          await expect(runner.getByTestId("assessment-notice")).toBeVisible();
          if (answer === "open") return;
          await runner.getByTestId("assessment-start").click();
          const count = answer === "disc" ? 24 : 1;
          for (let i = 0; i < count; i++) {
            if (answer === "disc") {
              await runner.getByTestId("assessment-most-0").click();
              await runner.getByTestId("assessment-least-1").click();
            } else {
              await runner.getByTestId(answer === "pass" ? "assessment-option-0" : "assessment-option-1").click();
            }
            if (i < count - 1) await runner.getByTestId("assessment-next").click();
          }
          await runner.getByTestId("assessment-submit").click();
          await runner.getByTestId("assessment-confirm").click();
          await expect(runner.getByTestId("assessment-submitted")).toBeVisible();
        } finally {
          await context.close();
        }
      }

      try {
        const unit = await owner.createUnit(`Assessments ${randomUUID().slice(0, 8)}`);
        const recruiter = await owner.createUser("assessment-recruiter", "member", [
          { business_unit_id: unit, role: "recruiter" },
        ]);
        const approver = await owner.createUser("assessment-manager", "member", [
          { business_unit_id: unit, role: "hiring_manager" },
        ]);
        const job = await openJob(app, unit, recruiter, approver);
        const root = new URL(`v1/business-units/${unit}`, app.monitor.apiBase);
        const headers = { Origin: origin };
        const template = async (data: Schema["CreateAssessmentTemplate"]) => {
          const response = await page.request.post(`${root}/assessment-templates`, { data, headers });
          expect(response.status()).toBe(201);
          const saved: Schema["AssessmentTemplateBody"] = await response.json();
          return saved.id;
        };
        const technical = await template({
          title: "Technical exercise",
          kind: "technical",
          time_limit_minutes: 30,
          questions: [
            {
              type: "single_choice",
              prompt: "Which number is even?",
              points: 10,
              options: [
                { label: "Two", correct: true },
                { label: "Three", correct: false },
              ],
            },
          ],
        });
        const disc = await template({ title: "DISC profile", kind: "disc" });
        const ideal = await page.request.put(`${job.url}/ideal-disc-profile`, {
          headers,
          data: { d: 3, i: 1, s: 1, c: 1 },
        });
        expect(ideal.status()).toBe(200);
        const add = async (candidate_id: string) => {
          const response = await page.request.post(`${job.url}/applications`, { headers, data: { candidate_id } });
          expect(response.status()).toBe(201);
          const saved: Schema["PipelineApplication"] = await response.json();
          return saved.id;
        };
        const firstEmail = uniqueEmail(account, "assessment-pass");
        const secondEmail = uniqueEmail(account, "assessment-fail");
        const first = await add(
          await owner.createCandidate(unit, { fullName: "Alex Example", email: firstEmail, locale: appLocale }),
        );
        const second = await add(
          await owner.createCandidate(unit, { fullName: "Robin Example", email: secondEmail, locale: appLocale }),
        );
        const phone = await add(
          await owner.createCandidate(unit, {
            fullName: "Sam Example",
            phone: `+55119${randomInt(10000000, 100000000)}`,
            locale: appLocale,
          }),
        );
        await app.open(job.path);
        await page.getByTestId("pipeline-stage-settings").click();
        await page.getByTestId("pipeline-stage-add").click();
        await page.getByTestId("pipeline-stage-name").fill("Exercise");
        await choose(page, "pipeline-stage-after", `pipeline-stage-after-${job.stage("screening")}`);
        const created = page.waitForResponse(
          (response) => response.url() === `${job.url}/stages` && response.request().method() === "POST",
        );
        await page.getByTestId("pipeline-stage-save").click();
        const stage: Schema["PipelineStage"] = await (await created).json();
        await page.getByTestId(`pipeline-stage-automation-${stage.id}`).click();
        await page.getByTestId("pipeline-automation-add").click();
        await choose(page, "pipeline-automation-type-0", "pipeline-automation-assessment-0");
        await choose(page, "assessment-template", `assessment-template-${technical}`);
        await page.getByTestId("assessment-passing").fill("70");
        await choose(page, "assessment-target", `assessment-target-${job.stage("interview")}`);
        await page.getByTestId("pipeline-automation-save").click();
        await expect(page.getByTestId("pipeline-automation-dialog")).toBeHidden();
        await page.getByTestId("pipeline-settings-back").click();

        const column = (id: string) => page.getByTestId(`pipeline-column-${id}`);
        const card = (id: string) => `pipeline-card-${id}`;
        const drawer = page.getByTestId("pipeline-application-sheet");
        const open = async (id: string) => {
          await page.getByTestId(`application-open-${id}`).click();
          await expect(page).toHaveURL((url) => url.searchParams.get("application") === id);
          await expect(drawer).toBeVisible();
        };
        const close = async () => {
          await page.getByTestId("pipeline-application-close").click();
          await expect(drawer).toBeHidden();
        };
        const send = async (id: string) => {
          await page.getByTestId("assessment-send").click();
          await choose(page, "assessment-template", `assessment-template-${id}`);
          await page.getByTestId("assessment-confirm").click();
          await expect(page.getByTestId("assessment-dialog")).toBeHidden();
        };
        for (const id of [first, second]) {
          await choose(page, `pipeline-move-${id}`, `pipeline-move-${id}-${stage.id}`);
          await expect(column(stage.id).getByTestId(card(id))).toBeVisible();
        }
        await run((await emailedAssessmentLink(firstEmail, 1)).href, "pass");
        await run((await emailedAssessmentLink(secondEmail, 1)).href, "fail");
        await page.reload();
        await expect(column(job.stage("interview")).getByTestId(card(first))).toBeVisible();
        await expect(column(stage.id).getByTestId(card(second))).toBeVisible();
        await expect(column(job.stage("rejected")).getByTestId(card(second))).toHaveCount(0);
        await open(second);
        await expect(drawer).toContainText(app.t("assessments.staff.notPassed"));
        await close();
        await open(first);
        const move = drawer.getByTestId(/^assessment-history-/);
        await expect(move).toContainText(app.t("assessments.staff.assessmentMove"));
        await move.click();
        await expect(drawer.getByTestId(/^assessment-[0-9a-f-]{36}$/)).toBeFocused();
        await send(disc);
        await run((await emailedAssessmentLink(firstEmail, 2)).href, "disc");
        await page.reload();
        // The application in the URL restores the open drawer on reload.
        await expect(drawer).toBeVisible();
        await expect(drawer.getByTestId(/^disc-polygon-/)).toHaveCount(2);
        await expect(drawer.getByTestId("disc-distance")).toBeVisible();
        await expect(drawer).toContainText(app.t("assessments.staff.selfReport"));
        for (const index of [0, 1]) {
          const values = await drawer.getByTestId(new RegExp(`^disc-value-${index}-`)).allTextContents();
          expect(values).toHaveLength(4);
          expect(values.reduce((total, value) => total + Number(value.replace(/[.%]/g, "")), 0)).toBe(10000);
        }
        const comparison = drawer.getByTestId(/^result-/).filter({ has: page.getByTestId("disc-distance") });
        await comparison.scrollIntoViewIfNeeded();
        await expect(comparison.getByTestId("disc-radar")).toBeInViewport({ ratio: 1 });
        await expect(comparison.getByTestId("disc-distance")).toBeInViewport({ ratio: 1 });
        await page.screenshot({ path: info.outputPath(`disc-results-${edition}-${appLocale}-${appTheme}.png`) });
        await close();
        await open(phone);
        await send(technical);
        await expect(drawer.getByTestId(/^delivery-/)).toHaveText(app.t("assessments.staff.delivery.no_email"));
        await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
        await drawer.getByTestId(/^share-/).click();
        await page.getByTestId("assessment-confirm").click();
        await page.getByTestId("assessment-copy").click();
        await expect(page.getByRole("status").filter({ hasText: app.t("assessments.staff.copied") })).toBeVisible();
        const link = await page.evaluate(() => navigator.clipboard.readText());
        await page.getByTestId("assessment-close").click();
        await expect(page.getByTestId("assessment-url")).toHaveCount(0);
        await run(link, "open");
        expect(errors).toEqual([]);
        expect(app.monitor.consoleErrors).toEqual([]);
        expect(app.monitor.pageErrors).toEqual([]);
      } finally {
        await owner.dispose();
      }
    });
  });
}
