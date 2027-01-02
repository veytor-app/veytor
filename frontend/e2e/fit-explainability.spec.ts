// ATS-006 S6 (resume parsing and matching spec §9 S6 6): a citation opens the resume on the quote,
// and a candidate who may see the criteria reads them and asks for a human review.

import { expect, test } from "./support/app-test";
import { createActiveUnit, createOpenJob, publishSite, visitorOnPhone } from "./support/career-journey";
import {
  applyWithConsent,
  openCandidatePortal,
  openExplanation,
  openFirstCitation,
  openScoredBoard,
  showCandidatesTheirCriteria,
} from "./support/explainability";
import { OwnerApi, uniqueEmail } from "./support/team-api";

test("a citation opens the resume, and the candidate sees the criteria and asks for a review", async ({
  app,
  account,
  browser,
}, testInfo) => {
  test.setTimeout(300_000);
  const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
  await app.signIn();
  const unit = await createActiveUnit(app, owner);
  const job = await createOpenJob(app, unit, "Product Engineer", [
    { name: "Engineering", weight: 60 },
    { name: "Welding", weight: 40 },
  ]);
  const site = await publishSite(app, unit);
  const visitor = await visitorOnPhone(browser, app, testInfo);
  try {
    const applicant = { name: "Cited Example", email: uniqueEmail(account, "explain") };
    await applyWithConsent(visitor, app, { site, id: job.id, title: job.title }, applicant, [
      "Position: Software Engineer | Example Co | 2020-01 |",
      "Skill: Engineering | 2020-01..",
      "Welding",
    ]);
    await openScoredBoard(app, job.id, 1);

    const { panel, items } = await openExplanation(app, unit, applicant.name);
    const cited = items.find((item) => item.citation !== null);
    const downgraded = items.find((item) => item.evidence === "unverified");
    if (cited?.citation?.source_type !== "resume" || !downgraded) {
      throw new Error("expected one cited and one downgraded criterion");
    }
    const downgradedKey = `${downgraded.dimension}-${downgraded.criterion_id}`;
    await expect(panel.getByTestId(`fit-explanation-not-found-${downgradedKey}`)).toBeVisible();
    await expect(panel.getByTestId(`fit-explanation-cite-${downgradedKey}`)).toHaveCount(0);
    await openFirstCitation(app, panel, cited.citation.quote);
    await app.page.screenshot({ path: testInfo.outputPath("citation.png"), animations: "disabled" });

    await showCandidatesTheirCriteria(app, job.id);

    await openCandidatePortal(visitor, app, applicant.email);
    const { page } = visitor;
    await expect(page.getByTestId(/^privacy-criterion-quote-/)).toHaveText(cited.citation.quote);
    await page.screenshot({ path: testInfo.outputPath("portal-criteria.png"), fullPage: true });
    await page.getByTestId(/^privacy-application-review-/).click();
    await page.getByTestId("field-review-message").fill("Please have a person look at my application.");
    await page.getByTestId("privacy-review-submit").click();
    await expect(page.getByTestId("privacy-request-detail")).toHaveAttribute("data-status", "open");
    await page.getByTestId("privacy-request-back").click();
    await expect(page.getByTestId(/^privacy-application-review-status-/)).toHaveText(
      app.t("candidates.requests.statuses.open"),
    );
    expect(visitor.errors).toEqual([]);
  } finally {
    await visitor.close();
    await owner.dispose();
  }
});
