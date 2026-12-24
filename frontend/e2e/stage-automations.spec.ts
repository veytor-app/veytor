import type { Page } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { expect, test } from "./support/app-test";
import { animationsFinished, findContrastFailures } from "./support/audits";
import { holdCandidateLock } from "./support/db-lock";
import { messagesWithSubject, waitForSubject } from "./support/mailpit";
import { openJob } from "./support/pipeline-job";
import { OwnerApi } from "./support/team-api";
import { randomUUID } from "node:crypto";

type Schema = components["schemas"];

async function choose(page: Page, trigger: string, option: string) {
  await page.getByTestId(trigger).click();
  await page.getByTestId(option).click();
}

test("a stage-entry email is sent once, and a move undone at once is skipped", async ({
  app,
  page,
  account,
  appLocale,
}, info) => {
  test.setTimeout(240_000);
  const origin = app.monitor.appOrigin;
  const headers = { Origin: origin };
  const owner = await OwnerApi.signIn(origin, account);
  try {
    const unit = await owner.createUnit(`Automations ${randomUUID().slice(0, 8)}`);
    const recruiter = await owner.createUser("automation-recruiter", "member", [
      { business_unit_id: unit, role: "recruiter" },
    ]);
    const approver = await owner.createUser("automation-manager", "member", [
      { business_unit_id: unit, role: "hiring_manager" },
    ]);
    const stayEmail = `automation-stay-${randomUUID()}@example.test`;
    const undoneEmail = `automation-undone-${randomUUID()}@example.test`;
    const stay = await owner.createCandidate(unit, { fullName: "Jordan Example", email: stayEmail, locale: appLocale });
    const undone = await owner.createCandidate(unit, {
      fullName: "Morgan Example",
      email: undoneEmail,
      locale: appLocale,
    });
    const job = await openJob(app, unit, recruiter, approver);
    const screening = job.stage("screening");
    const applied = job.stage("applied");
    const unitUrl = job.url.slice(0, job.url.indexOf("/jobs/"));
    const { organizationName } = await app.ownerNames();

    // The recruiter configures the automation on Screening.
    await app.open(job.path);
    await page.getByTestId("pipeline-stage-settings").click();
    await page.getByTestId(`pipeline-stage-automation-${screening}`).click();
    await page.getByTestId("pipeline-automation-add").click();
    await page.getByTestId("pipeline-automation-subject-0").fill("Welcome to {{company_name}}, {{candidate_name}}");
    await page
      .getByTestId("pipeline-automation-body-0")
      .fill("Hello {{candidate_name}}, your application for {{job_title}} is in review.");
    await page.getByTestId("pipeline-automation-save").click();
    await expect(page.getByTestId("pipeline-automation-dialog")).toBeHidden();
    await page.getByTestId("pipeline-settings-back").click();

    const addApplication = async (candidate: string) => {
      const created = await page.request.post(`${job.url}/applications`, {
        headers,
        data: { candidate_id: candidate },
      });
      expect(created.status()).toBe(201);
      const application: Schema["PipelineApplication"] = await created.json();
      return application.id;
    };
    const stayId = await addApplication(stay);
    const undoneId = await addApplication(undone);
    await page.reload();

    // Moving a card to Screening sends one email with the placeholders filled.
    await choose(page, `pipeline-move-${stayId}`, `pipeline-move-${stayId}-${screening}`);
    await expect(page.getByTestId(`pipeline-column-${screening}`).getByTestId(`pipeline-card-${stayId}`)).toBeVisible();
    const subject = `Welcome to ${organizationName}, Jordan Example`;
    const text = await waitForSubject(stayEmail, subject);
    expect(text).toContain("Hello Jordan Example, your application for Pipeline test role is in review.");
    expect(text).not.toContain("{{");
    await page.getByTestId(`application-open-${stayId}`).click();
    const run = page.getByTestId("pipeline-automation-runs").getByTestId(/^pipeline-automation-run-/);
    await expect(run).toHaveCount(1);
    await expect(run).toHaveAttribute("data-status", "sent", { timeout: 30_000 });
    await expect(run).toContainText(app.t("pipeline.runs.status.sent"));
    await animationsFinished(page);
    expect(await findContrastFailures(page, '[data-testid="pipeline-application-sheet"]')).toEqual([]);
    await page.screenshot({ path: info.outputPath("automation-run-sent.png") });
    expect(await messagesWithSubject(stayEmail, subject)).toHaveLength(1);
    await page.keyboard.press("Escape");
    await expect(page.getByTestId("pipeline-application-sheet")).toBeHidden();

    // A card moved into Screening and straight back is skipped, and no email goes out. Both moves
    // wait on the candidate's row, in this order, so the worker that the first move wakes queues
    // behind the second and finds the transition no longer the latest.
    const organization: Schema["Me"] = await (
      await page.request.get(new URL("v1/me", app.monitor.apiBase).toString())
    ).json();
    const lock = await holdCandidateLock(organization.organization.id, undone);
    const move = (from: string, to: string, expectedRevision: number) =>
      page.request.post(`${unitUrl}/applications/${undoneId}/move-stage`, {
        headers,
        data: { from_stage_id: from, to_stage_id: to, expected_revision: expectedRevision },
      });
    let moves: Awaited<ReturnType<typeof move>>[] = [];
    try {
      const inward = move(applied, screening, 0);
      await expect.poll(() => lock.waiters(), { message: "the move into Screening waits for the lock" }).toBe(1);
      const back = move(screening, applied, 1);
      await expect.poll(() => lock.waiters(), { message: "the move back waits for the lock" }).toBe(2);
      await lock.release();
      moves = await Promise.all([inward, back]);
    } finally {
      await lock.release().catch(() => undefined);
    }
    expect(moves.map((response) => response.status())).toEqual([200, 200]);
    await page.reload();
    await page.getByTestId(`application-open-${undoneId}`).click();
    const skipped = page.getByTestId("pipeline-automation-runs").getByTestId(/^pipeline-automation-run-/);
    await expect(skipped).toHaveCount(1);
    await expect(skipped).toHaveAttribute("data-status", "skipped", { timeout: 30_000 });
    await expect(skipped).toHaveAttribute("data-outcome", "stage_left");
    await expect(skipped).toContainText(app.t("pipeline.runs.outcome.stage_left"));
    expect(await messagesWithSubject(undoneEmail, `Welcome to ${organizationName}, Morgan Example`)).toHaveLength(0);
    await page.screenshot({ path: info.outputPath("automation-run-skipped.png") });
  } finally {
    await owner.dispose();
  }
});
