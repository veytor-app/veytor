// The shared steps of the live explanation journeys (resume parsing and matching spec §9 S6): a
// scored application with a text resume, its cited evidence, and the candidate's own view of it.

import { expect, type Locator, type Page } from "@playwright/test";

import type { components } from "../../src/lib/api-types.gen";
import type { AppDriver } from "./app-test";
import { confirmByEmail, fastApply, type Visitor } from "./career-journey";
import { testClientAddress } from "./client-address";
import { emailedPortalLink, messageCount } from "./mailpit";

type Schema = components["schemas"];

/**
 * A text PDF in the fake provider's resume format: one fact per line. Its explanation cites the
 * first line that names a criterion, and a quote under 12 characters is never verified, so a line
 * that is only a short criterion name gives a downgraded item.
 */
export async function textResume(page: Page, lines: string[]) {
  const sheet = await page.context().newPage();
  await sheet.setContent(["VEYTOR-RESUME-FIXTURE 1", ...lines].map((line) => `<p>${line}</p>`).join(""));
  const buffer = await sheet.pdf();
  await sheet.close();
  return { name: "resume.pdf", mimeType: "application/pdf", buffer };
}

/** Applies on the public page with consent to AI scoring, and confirms by email. */
export async function applyWithConsent(
  visitor: Visitor,
  app: AppDriver,
  jobPath: { site: string; title: string; id: string },
  applicant: { name: string; email: string },
  lines: string[],
) {
  const { page } = visitor;
  await page.goto(jobPath.site);
  await page.getByRole("link", { name: jobPath.title }).click();
  await expect(page).toHaveURL(`/careers/${app.account.organizationSlug}/jobs/${jobPath.id}`);
  const resume = await textResume(page, lines);
  await fastApply(
    page,
    app,
    { name: applicant.name, contact: { email: applicant.email } },
    { resume, aiScoring: true },
  );
  await confirmByEmail(page, app, applicant.email, 1);
}

/** Opens the board once background jobs have read and scored `count` resumes. */
export async function openScoredBoard(app: AppDriver, jobId: string, count: number) {
  await app.open(`/jobs/${jobId}/pipeline`);
  const scored = app.page.locator('[data-testid^="pipeline-fit-"][data-status="scored"]');
  await expect(async () => {
    await app.page.reload();
    await expect(scored).toHaveCount(count, { timeout: 2_000 });
  }).toPass({ timeout: 90_000 });
}

/** Opens an application's drawer on the board and returns its explanation and the API's copy. */
export async function openExplanation(app: AppDriver, unit: string, candidateName: string) {
  const { page } = app;
  const card = page.getByTestId(/^application-open-/).filter({ hasText: candidateName });
  const application = (await card.getAttribute("data-testid"))?.replace("application-open-", "");
  await card.click();
  const panel = page.getByTestId("fit-explanation");
  await expect(panel.getByTestId("fit-explanation-skill_relevance")).toBeVisible({ timeout: 90_000 });
  const url = new URL(`v1/business-units/${unit}/applications/${application}/fit`, app.monitor.apiBase);
  const fit: Schema["FitEvaluation"] = await (await page.request.get(url.toString())).json();
  return { panel, items: fit.explanation?.items ?? [] };
}

/** Opens the panel's first citation: the viewer marks exactly the quote and scrolls it into view. */
export async function openFirstCitation(app: AppDriver, panel: Locator, quote: string) {
  await panel
    .getByTestId(/^fit-explanation-cite-/)
    .first()
    .click();
  const mark = app.page.getByTestId("resume-viewer-citation");
  await expect(mark).toHaveText(quote, { useInnerText: false });
  await expect(mark).toBeInViewport();
  await expect(mark).toBeFocused();
}

/** Turns on the job's candidate visibility, on the matches page. */
export async function showCandidatesTheirCriteria(app: AppDriver, jobId: string) {
  await app.open(`/jobs/${jobId}/matches`);
  const toggle = app.page.getByTestId("match-candidate-visibility");
  await toggle.click();
  await app.page.getByTestId("match-candidate-visibility-confirm").click();
  await expect(toggle).toBeChecked();
  await expect(toggle).toBeEnabled();
}

const WITHHELD = /score|tier|weight|rank/i;

function keys(value: unknown): string[] {
  if (value === null || typeof value !== "object") return [];
  return Object.entries(value).flatMap(([key, member]) => [key, ...keys(member)]);
}

/**
 * Signs the candidate in from an emailed portal link and waits for "Your applications". The answer
 * behind it carries no score, tier, weight, or rank.
 */
export async function openCandidatePortal(visitor: Visitor, app: AppDriver, email: string) {
  const { page } = visitor;
  const organization = app.account.organizationSlug;
  const before = await messageCount(email);
  const asked = await page.request.post(new URL("v1/portal/links", app.monitor.apiBase).toString(), {
    headers: { Origin: app.monitor.appOrigin, "x-forwarded-for": testClientAddress() },
    data: { organization_slug: organization, email },
  });
  expect(asked.status()).toBe(202);
  const link = await emailedPortalLink(email, organization, before + 1);
  const listed = page.waitForResponse((response) => response.url().endsWith("/v1/portal/applications"));
  await page.goto(link.toString());
  const answer: unknown = await (await listed).json();
  expect(keys(answer).filter((key) => WITHHELD.test(key))).toEqual([]);
  await expect(page.getByTestId(/^privacy-application-evaluation-/)).toBeVisible();
}
