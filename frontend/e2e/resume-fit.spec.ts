// ATS-006 S5: the match score on the board and in the application drawer against the real API,
// with the deterministic fake provider reading a text resume and scoring it.

import type { Page } from "@playwright/test";

import { expect, test } from "./support/app-test";
import {
  confirmByEmail,
  createActiveUnit,
  createOpenJob,
  fastApply,
  publishSite,
  visitorOnPhone,
} from "./support/career-journey";
import { OwnerApi, uniqueEmail } from "./support/team-api";

/** A text PDF in the fake provider's resume format: one fact per line. */
async function textResume(page: Page) {
  const sheet = await page.context().newPage();
  const lines = [
    "VEYTOR-RESUME-FIXTURE 1",
    "Location: US | 80202 | Denver",
    "Position: Software Engineer | Example Co | 2020-01 |",
    "Skill: Engineering | 2020-01..",
  ];
  await sheet.setContent(lines.map((line) => `<p>${line}</p>`).join(""));
  const buffer = await sheet.pdf();
  await sheet.close();
  return { name: "resume.pdf", mimeType: "application/pdf", buffer };
}

test("a consented application shows its score on the card and one without consent says why not", async ({
  app,
  account,
  browser,
}, testInfo) => {
  test.setTimeout(240_000);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  await app.signIn();
  const unit = await createActiveUnit(app, owner);
  const job = await createOpenJob(app, unit, "Product Engineer");
  const path = await publishSite(app, unit);
  const visitor = await visitorOnPhone(browser, app, testInfo);
  try {
    const { page } = visitor;
    // The candidate without consent applies first, so a board sorted by score would move them.
    const applicants = [
      { name: "Unscored Example", aiScoring: false },
      { name: "Scored Example", aiScoring: true },
    ];
    for (const { name, aiScoring } of applicants) {
      const email = uniqueEmail(account, "fit");
      await page.goto(path);
      await page.getByRole("link", { name: job.title }).click();
      await fastApply(page, app, { name, contact: { email } }, { resume: await textResume(page), aiScoring });
      await confirmByEmail(page, app, email, 1);
    }

    await app.open(`/jobs/${job.id}/pipeline`);
    const names = app.page.getByTestId(/^application-open-/);
    const scores = app.page.getByTestId(/^pipeline-fit-[0-9a-f-]+$/);
    // The resume is read and scored by background jobs, which record no board event.
    await expect(async () => {
      await app.page.reload();
      await expect(scores.nth(1)).toHaveAttribute("data-status", "scored", { timeout: 2_000 });
    }).toPass({ timeout: 90_000 });
    await expect(names).toHaveText(applicants.map(({ name }) => name));
    await expect(scores.nth(1)).toHaveText(/\d[.,]\d$/);
    // The whole badge, not cut off by the card's one-line row.
    await expect(app.page.getByTestId(/^pipeline-fit-consent-/)).toBeInViewport({ ratio: 1 });
    await expect(scores.nth(0)).toHaveAttribute("data-status", "not_scored");
    await expect(app.page.getByTestId(/^pipeline-fit-.+-reason$/)).toHaveAttribute("data-reason", "no_consent");
    await app.page.screenshot({ path: testInfo.outputPath("resume-fit-board.png") });

    // The breakdown of the same application, as the API serves it.
    const cardScore = (await scores.nth(1).textContent())?.match(/\d[.,]\d$/)?.[0] ?? "";
    await names.nth(1).click();
    const score = app.page.getByTestId("application-fit-score");
    await expect(score).toHaveAttribute("data-status", "scored");
    await expect(score).toContainText(cardScore);
    await expect(app.page.getByTestId("application-fit-consent")).toHaveAttribute("data-status", "active");
    for (const component of ["overall_skill", "recent_skill", "seniority"]) {
      await expect(app.page.getByTestId(`application-fit-${component}`)).toBeVisible();
    }
    await expect(app.page.getByTestId(/^application-fit-criterion-/)).toContainText("Engineering");
    await app.page.screenshot({ path: testInfo.outputPath("resume-fit-drawer.png"), animations: "disabled" });
    expect(visitor.errors).toEqual([]);
  } finally {
    await visitor.close();
    await owner.dispose();
  }
});
