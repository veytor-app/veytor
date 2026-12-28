/**
 * Staff candidate and privacy pages (consent, privacy, and AI audit spec §9 S9), against the real
 * API through the one-origin static server, with real users and a real candidate: an owner arranges
 * a business unit with a recruiter through the API (`support/team-api.ts`); the candidate's emails
 * are read from the local Mailpit. No permission is stubbed and no data is written to the database
 * directly.
 *
 * - **Recruiter and candidate (AC 3):** the recruiter adds a candidate; the candidate opens the
 *   privacy notice email's portal link and grants AI evaluation in the portal; the recruiter sees
 *   the consent badge on the list and the candidate's page; the candidate asks for a human review;
 *   the recruiter resolves it on the candidate's page; the candidate reads the answer behind the
 *   portal sign-in. The candidate's review request and answer go through the portal API: their
 *   portal pages are a later slice (S8).
 * - **Register (AC 2):** an owner (`privacy.read`) resolves a dispute from `/settings/privacy`; a
 *   recruiter has no Privacy settings page, and a direct visit shows the `403` page.
 *
 * Runs in every project: `en-US` and `pt-BR`, Light and Dark.
 */
import type { Page } from "@playwright/test";

import { type AppDriver, expect, test } from "./support/app-test";
import { PageMonitor } from "./support/audits";
import { CandidatePortalApi, candidatesListRequests } from "./support/candidates";
import { useOwnClientAddress } from "./support/client-address";
import { loseAnswer } from "./support/lost-answer";
import { emailedPortalLink, waitForMessages } from "./support/mailpit";
import { actOffline } from "./support/offline";
import { OwnerApi, signInAs, uniqueEmail } from "./support/team-api";
import { randomUUID } from "node:crypto";

const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/;

/** The API URLs a scenario makes the page call, besides the session check and the readiness probe. */
class ApiCalls {
  readonly urls = new Set<string>();

  constructor(private readonly app: AppDriver) {}

  add(path: string): string {
    const url = new URL(path, this.app.monitor.apiBase).toString();
    this.urls.add(url);
    return url;
  }

  list(): string[] {
    return [...this.urls, ...candidatesListRequests(this.app.monitor)];
  }
}

async function screenshot(page: Page, name: string, outputPath: (name: string) => string): Promise<void> {
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await page.screenshot({ path: outputPath(name), fullPage: true });
}

/** Clicks and waits for the API's answer to `method url`. */
async function answerTo(page: Page, method: string, url: string, action: () => Promise<void>): Promise<number> {
  const answer = page.waitForResponse((response) => response.url() === url && response.request().method() === method);
  await action();
  return (await answer).status();
}

/** Picks an option of a Radix select by its test ID. */
async function choose(page: Page, triggerTestId: string, optionTestId: string): Promise<void> {
  await page.getByTestId(triggerTestId).click();
  const option = page.getByTestId(optionTestId);
  await option.click();
  await expect(option).toBeHidden();
}

/**
 * Fills in the resolution form and sends it: first empty, so both fields say what they need, then
 * with the outcome and the answer. Returns the status of the API's answer.
 */
async function resolveInDialog(app: AppDriver, resolveUrl: string, outcome: string, answer: string): Promise<number> {
  const { page } = app;
  const dialog = page.getByTestId("review-resolution-dialog");
  await expect(dialog).toBeVisible();
  await page.getByTestId("review-resolution-submit").click();
  await expect(page.getByTestId("field-review-resolution-error")).toHaveText(
    app.t("candidates.review.validation.resolutionRequired"),
  );
  await expect(page.getByTestId("field-review-response-error")).toHaveText(
    app.t("candidates.review.validation.responseRequired"),
  );
  await choose(page, "field-review-resolution", `review-resolution-option-${outcome}`);
  await page.getByTestId("field-review-response").fill(answer);
  app.monitor.expectFailedRequest(resolveUrl);
  await loseAnswer(page, {
    url: resolveUrl,
    method: "POST",
    act: () => page.getByTestId("review-resolution-submit").click(),
    message: page.getByTestId("review-resolution-error"),
    text: app.t("errors.unconfirmed"),
  });
  const status = await answerTo(page, "POST", resolveUrl, () => page.getByTestId("review-resolution-submit").click());
  await expect(dialog).toBeHidden();
  return status;
}

test.describe("Staff candidate and privacy pages", () => {
  test("a recruiter adds a candidate, sees the consent the candidate grants, and resolves their human review", async ({
    app,
    page,
    account,
    browser,
  }, testInfo) => {
    test.setTimeout(240_000);
    const slug = account.organizationSlug;
    const suffix = randomUUID().slice(0, 8);
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
    // Named to sort after the organization's own unit, so the owner's default unit never changes.
    const unitId = await owner.createUnit(`Workforce Candidates ${suffix}`);
    const recruiter = await owner.createUser("candidates-recruiter", "member", [
      { business_unit_id: unitId, role: "recruiter" },
    ]);
    await owner.dispose();
    const fullName = `Grace Candidate ${suffix}`;
    const email = uniqueEmail(account, "candidate");
    const message = `Please have a person look at my evaluation ${suffix}.`;
    const answer = `A recruiter reviewed your application again ${suffix}; the decision changed.`;
    const calls = new ApiCalls(app);
    const createUrl = calls.add(`v1/business-units/${unitId}/candidates`);
    calls.add(`v1/business-units/${unitId}/privacy-requests`);

    // The candidate's own browser, with a client address of its own and the shared page monitor.
    const candidateContext = await browser.newContext({ baseURL: app.monitor.appOrigin });
    const candidatePage = await candidateContext.newPage();
    const candidateMonitor = new PageMonitor(candidatePage, app.monitor.appOrigin);
    await useOwnClientAddress(candidatePage);

    try {
      await test.step("the recruiter sees the unit's empty candidates list and Add candidate", async () => {
        await signInAs(page, app.monitor.appOrigin, recruiter);
        app.signedIn();
        await app.open("/candidates");
        const root = page.getByTestId("page-candidates");
        await expect(root.getByRole("heading", { level: 1 })).toHaveText(app.t("nav.candidates"));
        await expect(page.getByTestId("nav-candidates")).toHaveAttribute("aria-current", "page");
        const empty = page.getByTestId("empty-state");
        await expect(empty.getByRole("heading")).toHaveText(app.t("candidates.empty.title"));
        await expect(empty).toContainText(app.t("candidates.empty.descriptionManage"));
        await expect(page.getByTestId("candidate-create")).toHaveText(app.t("candidates.addCandidate"));
        // A recruiter has no `privacy.read`: no Privacy settings page.
        await expect(page.getByTestId("nav-settings-privacy")).toHaveCount(0);
        await app.expectGlobalCriteria("nav.candidates", { apiRequests: calls.list() });
        await screenshot(page, `candidates-empty-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
      });

      let candidateId = "";
      await test.step("Add candidate creates the candidate and opens their page", async () => {
        await page.getByTestId("candidate-create").click();
        const dialog = page.getByTestId("candidate-create-dialog");
        await expect(dialog.getByRole("heading")).toHaveText(app.t("candidates.create.title"));
        // A candidate needs one identity key. This journey uses email to sign in to the portal.
        await page.getByTestId("field-candidate-full-name").fill(fullName);
        await page.getByTestId("candidate-create-submit").click();
        await expect(page.getByTestId("candidate-create-error")).toHaveText(
          app.t("errors.fields.candidate.identity_required"),
        );
        await page.getByTestId("field-candidate-email").fill("not-an-email");
        await page.getByTestId("candidate-create-submit").click();
        await expect(page.getByTestId("field-candidate-email-error")).toHaveText(
          app.t("candidates.create.validation.emailInvalid"),
        );
        await page.getByTestId("field-candidate-email").fill(email);
        await choose(page, "field-candidate-locale", `candidate-locale-option-${app.locale}`);
        await app.expectGlobalCriteria("nav.candidates", { apiRequests: calls.list() });
        await screenshot(page, `candidate-create-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
        const add = () => page.getByTestId("candidate-create-submit").click();
        await actOffline(page, add, page.getByTestId("candidate-create-error"), app.t("errors.notSent"));
        const created = page.waitForRequest((request) => request.url() === createUrl && request.method() === "POST");
        expect(await answerTo(page, "POST", createUrl, () => page.getByTestId("candidate-create-submit").click())).toBe(
          201,
        );
        expect((await created).postDataJSON()).toEqual({
          full_name: fullName,
          email,
          phone: null,
          locale: app.locale,
        });
        await expect(page).toHaveURL(new RegExp(`/candidates/${UUID.source}$`));
        candidateId = new URL(page.url()).pathname.split("/").at(-1) ?? "";
        calls.add(`v1/business-units/${unitId}/candidates/${candidateId}`);
        calls.add(`v1/business-units/${unitId}/candidates/${candidateId}/applications`);
        calls.add(`v1/business-units/${unitId}/candidates/${candidateId}/documents`);
        calls.add(`v1/business-units/${unitId}/candidates/${candidateId}/resume-parses`);
        // The job preferences form reads the contract types of the unit's country.
        calls.add("v1/countries/BR/job-profile");

        // AC 1: the candidate's page with their details, consent status, requests, and AI evaluations.
        const root = page.getByTestId("page-candidate");
        await expect(root).toHaveAttribute("data-candidate-id", candidateId);
        await expect(page.getByTestId("candidate-heading")).toHaveText(fullName);
        await expect(page.getByTestId("candidate-email")).toHaveText(email);
        await expect(page.getByTestId("candidate-phone")).toHaveCount(0);
        await expect(page.getByTestId("candidate-locale")).toHaveText(app.t(`jobs.languages.${app.locale}`));
        await expect(page.getByTestId("candidate-retention")).not.toBeEmpty();
        for (const purpose of ["ai_scoring", "interview_recording", "talent_pool"]) {
          await expect(page.getByTestId(`candidate-consent-${purpose}-status`)).toHaveText(
            app.t("privacy.consents.status.none"),
          );
        }
        await expect(page.getByTestId("candidate-requests-empty")).toHaveText(app.t("candidates.detail.requestsEmpty"));
        // The AI audit log needs `privacy.read`: the page says so and asks the API nothing.
        await expect(page.getByTestId("candidate-ai-restricted")).toHaveText(app.t("candidates.detail.aiRestricted"));
        await app.expectGlobalCriteria("candidates.detail.pageTitle", { apiRequests: calls.list() });
        await screenshot(page, `candidate-new-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
      });

      await test.step("a visible duplicate email returns focus to the email field", async () => {
        app.monitor.expectErrorResponse({ url: createUrl, status: 409 });
        await app.open("/candidates");
        await page.getByTestId("candidate-create").click();
        await page.getByTestId("field-candidate-full-name").fill(fullName);
        const emailField = page.getByTestId("field-candidate-email");
        await emailField.fill(email);
        expect(await answerTo(page, "POST", createUrl, () => page.getByTestId("candidate-create-submit").click())).toBe(
          409,
        );
        await expect(page.getByTestId("field-candidate-email-error")).toHaveText(
          app.t("candidates.create.conflicts.email"),
        );
        await expect(page.getByTestId("candidate-conflict-email")).toHaveAttribute(
          "href",
          `/candidates/${candidateId}`,
        );
        await expect(emailField).toBeFocused();
        await expect(page.getByTestId("candidate-create-error")).toHaveCount(0);
        await page.getByTestId("candidate-create-cancel").click();
        // The API deliberately returns an empty list to a writer who cannot see the holder.
        await page.route(
          createUrl,
          async (route) => {
            await route.fulfill({
              status: 409,
              contentType: "application/problem+json",
              json: {
                type: "urn:talvoro:problem:candidate-key-held",
                title: "Candidate Key Held",
                status: 409,
                conflicts: [],
              },
            });
          },
          { times: 1 },
        );
        await page.getByTestId("candidate-create").click();
        await page.getByTestId("field-candidate-full-name").fill(fullName);
        await emailField.fill(email);
        expect(await answerTo(page, "POST", createUrl, () => page.getByTestId("candidate-create-submit").click())).toBe(
          409,
        );
        await expect(page.getByTestId("candidate-create-error")).toHaveText(app.t("candidates.create.failed"));
        await expect(page.getByTestId("field-candidate-email-error")).toHaveCount(0);
        await expect(page.getByTestId("candidate-conflict-email")).toHaveCount(0);
        await page.getByTestId("candidate-create-cancel").click();
        await app.open(`/candidates/${candidateId}`);
      });

      await test.step("the candidate grants AI evaluation in the portal through the emailed link", async () => {
        // Creating the candidate emailed them the privacy notice with a portal link.
        const link = await emailedPortalLink(email, slug, 1);
        await candidatePage.goto(link.toString());
        await expect(candidatePage.getByTestId("privacy-portal")).toBeVisible();
        await expect(candidatePage.getByTestId("privacy-candidate-name")).toHaveText(fullName);
        await candidatePage.getByTestId("consent-grant-ai_scoring").click();
        await expect(candidatePage.getByTestId("consent-status-ai_scoring")).toHaveAttribute("data-status", "active");
      });

      await test.step("the recruiter sees the consent badge on the candidate's page and on the list", async () => {
        await page.reload();
        const badge = page.getByTestId("candidate-consent-ai_scoring-status");
        await expect(badge).toHaveText(app.t("privacy.consents.status.active"));
        await expect(badge).toHaveAttribute("data-status", "active");
        await expect(page.getByTestId("candidate-consent-ai_scoring-since")).toBeVisible();
        await expect(page.getByTestId("candidate-consent-interview_recording-status")).toHaveText(
          app.t("privacy.consents.status.none"),
        );
        await app.expectGlobalCriteria("candidates.detail.pageTitle", { apiRequests: calls.list() });
        await screenshot(page, `candidate-consent-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));

        await page.getByTestId("candidate-back").click();
        const row = page.getByTestId(`candidate-row-${candidateId}`);
        await expect(row.getByTestId("candidate-row-name")).toHaveText(fullName);
        // The name cell truncates; its link carries the whole name as a tooltip.
        await expect(row.getByTestId("candidate-row-link")).toHaveAttribute("title", fullName);
        await expect(row.getByTestId("candidate-row-email")).toHaveText(email);
        await expect(row.getByTestId("candidate-row-consent-ai_scoring-status")).toHaveText(
          app.t("privacy.consents.status.active"),
        );
        await expect(row.getByTestId("candidate-row-consent-talent_pool-status")).toHaveText(
          app.t("privacy.consents.status.none"),
        );
        await expect(row.getByTestId("candidate-row-retention")).not.toBeEmpty();
        await app.expectGlobalCriteria("nav.candidates", { apiRequests: calls.list() });
        await screenshot(page, `candidates-list-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
      });

      // The candidate asks for a human review in their portal session; the API emails a confirmation.
      const portal = CandidatePortalApi.ofBrowser(candidateContext, app.monitor.appOrigin);
      try {
        const requestId = await portal.requestReview("human_review", message);
        await waitForMessages(email, 2);
        const resolveUrl = calls.add(`v1/business-units/${unitId}/privacy-requests/${requestId}/resolve`);

        await test.step("the recruiter resolves the human review on the candidate's page", async () => {
          await page.getByTestId(`candidate-row-${candidateId}`).getByTestId("candidate-row-link").click();
          const row = page.getByTestId(`candidate-request-${requestId}`);
          await expect(row).toHaveAttribute("data-status", "open");
          await expect(row.getByTestId("candidate-request-kind")).toHaveText(
            app.t("candidates.requests.kinds.human_review"),
          );
          await expect(row.getByTestId("candidate-request-status")).toHaveText(
            app.t("candidates.requests.statuses.open"),
          );
          await expect(row.getByTestId("candidate-request-message")).toHaveText(message);
          await app.expectGlobalCriteria("candidates.detail.pageTitle", { apiRequests: calls.list() });
          await screenshot(page, `candidate-review-open-${testInfo.project.name}.png`, (name) =>
            testInfo.outputPath(name),
          );

          await row.getByTestId("candidate-request-resolve").click();
          await expect(page.getByTestId("review-resolution-message")).toHaveText(message);
          await screenshot(page, `candidate-review-form-${testInfo.project.name}.png`, (name) =>
            testInfo.outputPath(name),
          );
          expect(await resolveInDialog(app, resolveUrl, "changed", answer)).toBe(200);
          await expect(row).toHaveAttribute("data-status", "completed");
          await expect(row.getByTestId("candidate-request-status")).toHaveText(
            app.t("candidates.requests.statuses.completed"),
          );
          await expect(row.getByTestId("candidate-request-resolution")).toHaveText(
            app.t("candidates.requests.resolutions.changed"),
          );
          await expect(row.getByTestId("candidate-request-resolve")).toHaveCount(0);
          await app.expectGlobalCriteria("candidates.detail.pageTitle", { apiRequests: calls.list() });
          await screenshot(page, `candidate-review-resolved-${testInfo.project.name}.png`, (name) =>
            testInfo.outputPath(name),
          );
        });

        await test.step("the candidate reads the answer behind the portal sign-in", async () => {
          // The email only says an answer is ready (spec §7.5); the answer itself is in the portal.
          await waitForMessages(email, 3);
          const detail = await portal.readRequest(requestId);
          expect(detail).toMatchObject({ id: requestId, status: "completed", resolution: "changed", response: answer });
        });
      } finally {
        await portal.dispose();
      }

      // The candidate's browser: no console error, no page error, no unexpected error response.
      await candidateMonitor.idle();
      expect(candidateMonitor.consoleErrors, "candidate console errors").toEqual([]);
      expect(candidateMonitor.pageErrors, "candidate page errors").toEqual([]);
      candidateMonitor.expectNoErrorResponses();
    } finally {
      await candidateContext.close();
    }
  });

  test("an owner resolves a dispute from the privacy request register; a recruiter has no register", async ({
    app,
    page,
    account,
  }, testInfo) => {
    test.setTimeout(180_000);
    const slug = account.organizationSlug;
    const suffix = randomUUID().slice(0, 8);
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
    const unitId = await owner.createUnit(`Workforce Register ${suffix}`);
    const recruiter = await owner.createUser("register-recruiter", "member", [
      { business_unit_id: unitId, role: "recruiter" },
    ]);
    const email = uniqueEmail(account, "candidate");
    await owner.createCandidate(unitId, { fullName: `Ada Candidate ${suffix}`, email, locale: app.locale });
    await owner.dispose();
    const portal = await CandidatePortalApi.signIn(app.monitor.appOrigin, await emailedPortalLink(email, slug, 1));
    const message = `My phone number on file is wrong ${suffix}.`;
    const answer = `We checked the record ${suffix}; no phone number is stored.`;
    let requestId = "";
    try {
      requestId = await portal.requestReview("dispute", message);
    } finally {
      await portal.dispose();
    }
    const calls = new ApiCalls(app);
    calls.add("v1/privacy-requests");
    calls.add("v1/privacy/code-channel");
    const resolveUrl = calls.add(`v1/business-units/${unitId}/privacy-requests/${requestId}/resolve`);

    await test.step("the owner opens the register and resolves the dispute", async () => {
      await app.open("/settings/privacy");
      const root = page.getByTestId("page-settings-privacy");
      await expect(root.getByRole("heading", { level: 1 })).toHaveText(app.t("nav.settingsPrivacy"));
      await expect(page.getByTestId("nav-settings-privacy")).toHaveAttribute("aria-current", "page");
      const row = page.getByTestId(`privacy-register-row-${requestId}`);
      await expect(row).toHaveAttribute("data-status", "open");
      await expect(row.getByTestId("privacy-register-kind")).toHaveText(app.t("candidates.requests.kinds.dispute"));
      await expect(row.getByTestId("privacy-register-status")).toHaveText(app.t("candidates.requests.statuses.open"));
      await expect(row.getByTestId("privacy-register-unit")).toHaveText(`Workforce Register ${suffix}`);
      // The register lists overdue requests first (spec §9 S9 AC 2): no overdue row after one that is not.
      const overdue = await page
        .getByTestId("privacy-register-table")
        .locator("tbody tr")
        .evaluateAll((rows) => rows.map((tr) => tr.getAttribute("data-overdue")));
      expect(overdue).toEqual([...overdue].sort((a, b) => Number(b === "true") - Number(a === "true")));
      await app.expectGlobalCriteria("nav.settingsPrivacy", { apiRequests: calls.list() });
      await screenshot(page, `privacy-register-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));

      await row.getByTestId("privacy-register-resolve").click();
      await expect(page.getByTestId("review-resolution-message")).toHaveText(message);
      expect(await resolveInDialog(app, resolveUrl, "not_applicable", answer)).toBe(200);
      await expect(row).toHaveAttribute("data-status", "completed");
      await expect(row.getByTestId("privacy-register-resolution")).toHaveText(
        app.t("candidates.requests.resolutions.not_applicable"),
      );
      await expect(row.getByTestId("privacy-register-resolve")).toHaveCount(0);
      await app.expectGlobalCriteria("nav.settingsPrivacy", { apiRequests: calls.list() });
      await screenshot(page, `privacy-register-resolved-${testInfo.project.name}.png`, (name) =>
        testInfo.outputPath(name),
      );
    });

    await test.step("a recruiter has no Privacy settings page, and a direct visit shows the 403 page", async () => {
      await signInAs(page, app.monitor.appOrigin, recruiter);
      await page.goto("/settings/privacy");
      await expect(page.getByTestId("forbidden-page")).toBeVisible();
      await expect(page.getByTestId("page-settings-privacy")).toHaveCount(0);
      await expect(page.getByTestId("settings-subnav")).toBeVisible();
      await expect(page.getByTestId("nav-settings-privacy")).toHaveCount(0);
      await app.expectGlobalCriteria("nav.settingsPrivacy", { apiRequests: calls.list() });
      await screenshot(page, `privacy-register-403-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
    });
  });
});
