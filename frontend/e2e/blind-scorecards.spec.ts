import type { Page } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import { expect, test } from "./support/app-test";
import { animationsFinished, findContrastFailures } from "./support/audits";
import { chooseLocale } from "./support/locale";
import type { AppLocale } from "./support/locale-bundles";
import { openJob } from "./support/pipeline-job";
import { OwnerApi, signInAs } from "./support/team-api";
import { randomUUID } from "node:crypto";

type Schema = components["schemas"];

async function openAs(page: Page, origin: string, user: Parameters<typeof signInAs>[2], locale: AppLocale) {
  await signInAs(page, origin, user);
  await page.goto("/interviews");
  await expect(page.getByTestId("page-interviews")).toBeVisible();
  if (locale !== "en-US") {
    await chooseLocale(page, locale);
  }
  await expect(page.locator("html")).toHaveAttribute("lang", locale);
}

async function openRequest(page: Page, group: "requested" | "submitted") {
  await page
    .getByTestId(`interviews-${group}`)
    .getByTestId(/^interviews-request-/)
    .click();
  await expect(page.getByTestId("scorecard-sheet")).toBeVisible();
}

test("a blind scorecard unlocks the others' scorecards only after the reader submits", async ({
  app,
  page,
  browser,
  account,
  appLocale,
  appTheme,
}, info) => {
  test.setTimeout(240_000);
  const origin = app.monitor.appOrigin;
  const headers = { Origin: origin };
  const owner = await OwnerApi.signIn(origin, account);
  const contexts = await Promise.all([
    browser.newContext({ baseURL: origin, colorScheme: appTheme }),
    browser.newContext({ baseURL: origin, colorScheme: appTheme }),
    browser.newContext({ baseURL: origin, colorScheme: appTheme }),
  ]);
  try {
    const unit = await owner.createUnit(`Scorecards ${randomUUID().slice(0, 8)}`);
    const recruiter = await owner.createUser("scorecard-recruiter", "member", [
      { business_unit_id: unit, role: "recruiter" },
    ]);
    const approver = await owner.createUser("scorecard-manager", "member", [
      { business_unit_id: unit, role: "hiring_manager" },
    ]);
    const interviewerA = await owner.createUser("scorecard-a", "member", [
      { business_unit_id: unit, role: "interviewer" },
    ]);
    const interviewerB = await owner.createUser("scorecard-b", "member", [
      { business_unit_id: unit, role: "interviewer" },
    ]);
    const candidate = await owner.createCandidate(unit, {
      fullName: "Jordan Example",
      email: `scorecard-candidate-${randomUUID()}@example.test`,
      locale: appLocale,
    });
    const job = await openJob(app, unit, recruiter, approver);
    const interview = job.stage("interview");
    const unitUrl = job.url.slice(0, job.url.indexOf("/jobs/"));

    const created = await page.request.post(`${job.url}/applications`, { headers, data: { candidate_id: candidate } });
    expect(created.status()).toBe(201);
    const application: Schema["PipelineApplication"] = await created.json();
    const moved = await page.request.post(`${unitUrl}/applications/${application.id}/move-stage`, {
      headers,
      data: { from_stage_id: job.stage("applied"), to_stage_id: interview, expected_revision: application.revision },
    });
    expect(moved.status()).toBe(200);

    // The recruiter writes the Interview stage's scorecard template in the stage settings.
    const templateUrl = `${job.url}/stages/${interview}/scorecard-template`;
    await app.open(job.path);
    await page.getByTestId("pipeline-stage-settings").click();
    app.monitor.expectErrorResponse({ url: templateUrl, status: 404 });
    await page.getByTestId(`pipeline-stage-template-${interview}`).click();
    await page.getByTestId("scorecard-template-copy").click();
    await expect(page.getByTestId("scorecard-template-copy-empty")).toBeVisible();
    await page.getByTestId("scorecard-template-add").click();
    await page.getByTestId("scorecard-template-name-0").fill("Problem solving");
    await page.getByTestId("scorecard-template-add").click();
    await page.getByTestId("scorecard-template-name-1").fill("Communication");
    await page.getByTestId("scorecard-template-save").click();
    await expect(page.getByTestId("scorecard-template-dialog")).toBeHidden();
    await expect(page.getByTestId(`pipeline-stage-${interview}`)).toContainText(
      app.t("pipeline.scorecards.template.has"),
    );
    const template: Schema["StageScorecardTemplate"] = await (await page.request.get(templateUrl)).json();
    expect(template.attributes.map(({ name }) => name)).toEqual(["Problem solving", "Communication"]);

    // The recruiter puts interviewers A and B on the Interview panel from the application drawer.
    await page.getByTestId("pipeline-settings-back").click();
    await page.getByTestId(`application-open-${application.id}`).click();
    await page.getByTestId(`panel-edit-${interview}`).click();
    await page.getByTestId(`panel-member-${interviewerA.id}`).click();
    await page.getByTestId(`panel-member-${interviewerB.id}`).click();
    // The hiring manager is on the panel too: they reach the scorecard through the application drawer.
    await page.getByTestId(`panel-member-${approver.id}`).click();
    await page.getByTestId("panel-editor-save").click();
    await expect(page.getByTestId("panel-editor-dialog")).toBeHidden();
    for (const user of [interviewerA, interviewerB]) {
      await expect(page.getByTestId(`scorecard-panel-member-${user.id}`)).toHaveAttribute("data-status", "requested");
    }

    const [contextA, contextB, contextC] = contexts;
    const pageA = await contextA?.newPage();
    const pageB = await contextB?.newPage();
    if (!pageA || !pageB) throw new Error("The interviewer contexts have no page.");
    await Promise.all([openAs(pageA, origin, interviewerA, appLocale), openAs(pageB, origin, interviewerB, appLocale)]);

    // Interviewer A keeps a second tab open on the same scorecard and types there too.
    const secondTab = await contextA?.newPage();
    if (!secondTab) throw new Error("The interviewer context has no second page.");
    await secondTab.goto("/interviews");
    await openRequest(secondTab, "requested");
    const typedNote = `A-second-tab-note-${randomUUID()}`;
    const typedRating = `A-second-tab-rating-note-${randomUUID()}`;
    await secondTab.getByTestId(`scorecard-note-${template.attributes[0]?.id}`).fill(typedRating);
    await secondTab.getByTestId("scorecard-recommendation-choice-no").click();
    await secondTab.getByTestId("scorecard-notes-input").fill(typedNote);

    // Interviewer A, in the first context, submits.
    const secretNote = `A-private-note-${randomUUID()}`;
    const secretRating = `A-private-rating-note-${randomUUID()}`;
    await openRequest(pageA, "requested");
    await expect(pageA.getByTestId("scorecard-lock-notice")).toHaveText(app.t("pipeline.scorecards.lockNotice"));
    const [first, second] = template.attributes;
    if (!first || !second) throw new Error("The template has no attributes.");
    await pageA.getByTestId(`scorecard-rating-${first.id}-strong_yes`).click();
    await pageA.getByTestId(`scorecard-note-${first.id}`).fill(secretRating);
    await pageA.getByTestId(`scorecard-rating-${second.id}-not_assessed`).click();
    await expect(pageA.getByTestId("scorecard-submit")).toBeDisabled();
    await pageA.getByTestId("scorecard-recommendation-choice-yes").click();
    await pageA.getByTestId("scorecard-notes-input").fill(secretNote);
    await pageA.getByTestId("scorecard-submit").click();
    await expect(pageA.getByTestId("scorecard-confirm-dialog")).toContainText(
      app.t("pipeline.scorecards.confirmDescription"),
    );
    await pageA.getByTestId("scorecard-confirm").click();
    await expect(pageA.getByTestId(`scorecard-submission-${interviewerA.id}`)).toContainText(secretNote);

    // The second tab's submit is refused: what was typed there stays, and the tab says so.
    await secondTab.getByTestId("scorecard-submit").click();
    await secondTab.getByTestId("scorecard-confirm").click();
    const unsaved = secondTab.getByTestId("scorecard-unsaved");
    await expect(unsaved).toContainText(app.t("pipeline.scorecards.unsaved"));
    await expect(unsaved).toContainText(typedNote);
    await expect(unsaved).toContainText(typedRating);
    await expect(secondTab.getByTestId(`scorecard-submission-${interviewerA.id}`)).toContainText(secretNote);
    await secondTab.screenshot({ path: info.outputPath("scorecard-second-tab.png") });
    await secondTab.close();

    // Interviewer B, in the second context, sees the lock and A's status, and none of A's content.
    const received: Promise<string>[] = [];
    pageB.on("response", (response) => {
      if (response.url().includes("/v1/")) received.push(response.text().catch(() => ""));
    });
    await pageB.reload();
    await expect(pageB.getByTestId("page-interviews")).toBeVisible();
    await openRequest(pageB, "requested");
    await expect(pageB.getByTestId("scorecard-lock-notice")).toBeVisible();
    await expect(pageB.getByTestId(`scorecard-panel-member-${interviewerA.id}`)).toHaveAttribute(
      "data-status",
      "submitted",
    );
    await expect(pageB.getByTestId("scorecard-stage")).toHaveAttribute("data-locked", "true");
    await expect(pageB.getByTestId(`scorecard-submission-${interviewerA.id}`)).toHaveCount(0);
    expect(await pageB.content(), "B's DOM").not.toContain(secretNote);
    expect(await pageB.content(), "B's DOM").not.toContain(secretRating);
    for (const body of await Promise.all(received)) {
      expect(body, "a response B received").not.toContain(secretNote);
      expect(body, "a response B received").not.toContain(secretRating);
    }

    // In the drawer too, what was typed stays when another tab submitted first.
    const drawer = await contextC?.newPage();
    if (!drawer) throw new Error("The hiring manager's context has no page.");
    await openAs(drawer, origin, approver, appLocale);
    await drawer.goto(`${job.path}?application=${application.id}`);
    await drawer.getByTestId(`scorecard-open-${interview}`).click();
    await drawer.getByTestId("scorecard-recommendation-choice-no").click();
    const drawerNote = `drawer-note-${randomUUID()}`;
    await drawer.getByTestId("scorecard-notes-input").fill(drawerNote);
    const elsewhere = await drawer.request.post(
      `${unitUrl}/applications/${application.id}/stages/${interview}/scorecard`,
      {
        headers,
        data: {
          ratings: [first, second].map(({ id }) => ({ attribute_id: id, rating: null, note: null })),
          recommendation: "yes",
          notes: null,
        },
      },
    );
    expect(elsewhere.status(), await elsewhere.text()).toBe(201);
    // The pipeline is live: the drawer reads the other submission on its own, and the form gives way to it.
    await expect(drawer.getByTestId(`scorecard-submission-${approver.id}`)).toBeVisible();
    await expect(drawer.getByTestId("scorecard-submit")).toHaveCount(0);
    await expect(drawer.getByTestId("scorecard-unsaved")).toContainText(drawerNote);
    await drawer.screenshot({ path: info.outputPath("scorecard-drawer-tab.png") });

    // B submits and sees A's scorecard at once, without a reload.
    let navigations = 0;
    pageB.on("framenavigated", () => {
      navigations += 1;
    });
    const listed = pageB.waitForResponse(
      (response) => response.url().endsWith("/scorecard") && response.request().method() === "POST",
    );
    await pageB.getByTestId(`scorecard-rating-${first.id}-yes`).click();
    await pageB.getByTestId(`scorecard-rating-${second.id}-no`).click();
    await pageB.getByTestId("scorecard-recommendation-choice-strong_yes").click();
    await animationsFinished(pageB);
    expect(await findContrastFailures(pageB, '[data-testid="scorecard-sheet"]')).toEqual([]);
    const original = pageB.viewportSize();
    if (!original) throw new Error("The browser has no configured viewport.");
    for (const viewport of [
      { width: 1440, height: 900 },
      { width: 1024, height: 768 },
      { width: 768, height: 768 },
      { width: 390, height: 800 },
    ]) {
      await pageB.setViewportSize(viewport);
      await animationsFinished(pageB);
      const sheet = pageB.getByTestId("scorecard-sheet");
      expect(
        await sheet.evaluate((element) => element.scrollWidth <= element.clientWidth),
        "no horizontal scroll",
      ).toBe(true);
      await pageB.screenshot({ path: info.outputPath(`scorecard-locked-${viewport.width}.png`) });
    }
    await pageB.setViewportSize(original);
    await pageB.getByTestId("scorecard-submit").click();
    await pageB.getByTestId("scorecard-confirm").click();
    expect((await listed).status()).toBe(201);
    await expect(pageB.getByTestId(`scorecard-submission-${interviewerA.id}`)).toContainText(secretNote);
    await expect(pageB.getByTestId(`scorecard-submission-${interviewerB.id}`)).toBeVisible();
    await expect(pageB.getByTestId("scorecard-lock-notice")).toHaveCount(0);
    expect(navigations, "page navigations after the submission").toBe(0);

    // A reloads and sees B's scorecard.
    await pageA.reload();
    await expect(pageA.getByTestId("page-interviews")).toBeVisible();
    await openRequest(pageA, "submitted");
    await expect(pageA.getByTestId(`scorecard-submission-${interviewerB.id}`)).toBeVisible();
    await pageA.screenshot({ path: info.outputPath("scorecard-unlocked.png") });

    // A submitted scorecard is final: the form is gone and a second submission is refused.
    await expect(pageA.getByTestId("scorecard-form")).toHaveCount(0);
    const again = await pageA.request.post(`${unitUrl}/applications/${application.id}/stages/${interview}/scorecard`, {
      headers,
      data: { ratings: [], recommendation: "yes" },
    });
    expect(again.status()).toBe(409);

    // The recruiter reads both scorecards, with the panel, from the application drawer.
    await page.reload();
    await expect(page.getByTestId("pipeline-application-sheet")).toBeVisible();
    await page.getByTestId(`scorecard-open-${interview}`).click();
    for (const user of [interviewerA, interviewerB]) {
      await expect(page.getByTestId(`scorecard-submission-${user.id}`)).toBeVisible();
    }
    await expect(page.getByTestId(`scorecard-submission-${interviewerA.id}`)).toContainText(secretNote);
  } finally {
    await Promise.all(contexts.map((context) => context.close()));
    await owner.dispose();
  }
});
