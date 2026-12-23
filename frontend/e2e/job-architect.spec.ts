/**
 * The AI Job Architect in the job editor (job requisitions spec §9 S7), against the real API with
 * the deterministic fake provider and no real key (ADR 0005 A5): the Community API answers from the
 * committed fixture of the job's language, and the Enterprise API, which has no LLM configuration,
 * answers `409 ai-not-configured`. Real users, no permission stubbed; only the gateway's `429` and
 * `502`, which the fake provider cannot be made to give at a fixed moment, are answered by the
 * test for the one call it names.
 *
 * - **Proposal:** a recruiter writes a brief and gets the proposal in the job's language with
 *   criteria summing to 100, next to the current values, with the AI notice; applies only the
 *   title, then the rest; nothing is saved before the usual save; saves, reloads, and sees it.
 * - **Errors:** `429` says when to try again, `502` offers a retry that works.
 * - **Not configured (Enterprise API):** an administrator gets the link to `/settings/ai`, a
 *   recruiter is told to ask an administrator.
 *
 * Runs in every project: `en-US` and `pt-BR`, Light and Dark.
 */
import type { Page } from "@playwright/test";

import type { ComplianceFinding } from "../src/lib/jobs/api";
import { enterpriseAccountFor } from "./support/accounts";
import { type AppDriver, expect, test } from "./support/app-test";
import { enterpriseAppOrigin } from "./support/editions";
import { jobsListRequests } from "./support/jobs-list";
import { OwnerApi, signInAs } from "./support/team-api";
import { randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";

/**
 * The committed fixtures of the fake provider (`crates/ats-core/src/country_packs/generic`), read
 * from the repository so the proposal the page shows is compared with the file the API serves.
 */
type Fixture = {
  title: string;
  criteria: { name: string; weight: string }[];
  knockout: string[];
  attributes: string[];
};

function loadFixture(locale: string): Fixture {
  const file = new URL(`../../crates/ats-core/src/country_packs/generic/job_architect.${locale}.json`, import.meta.url);
  const raw = JSON.parse(readFileSync(file, "utf8")) as {
    title: string;
    criteria: { name: string; weight: number }[];
    knockout_questions: { question: string }[];
    scorecard_template: { attributes: { name: string }[] };
  };
  return {
    title: raw.title,
    criteria: raw.criteria.map(({ name, weight }) => ({ name, weight: String(weight) })),
    knockout: raw.knockout_questions.map(({ question }) => question),
    attributes: raw.scorecard_template.attributes.map(({ name }) => name),
  };
}

/** A spent budget renews at the start of the next UTC month: 19 days away, as the API sends it. */
const BUDGET_RETRY_AFTER = 1_641_600;
const BRIEF = "A senior engineer to run the reliability work of our platform team.";
const ORIGINAL_DESCRIPTION = "Original description written by the recruiter.";

async function screenshot(page: Page, name: string, outputPath: (name: string) => string): Promise<void> {
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await page.screenshot({ path: outputPath(name), fullPage: true });
}

/** Creates a draft through "New job", sets its language, and returns its architect URL. */
async function createDraft(app: AppDriver, unitId: string, title: string, language: string): Promise<string> {
  const { page } = app;
  await app.open("/jobs");
  await page.getByTestId("job-create").click();
  await page.getByTestId("field-job-create-title").fill(title);
  await page.getByTestId("job-create-submit").click();
  await expect(page.getByTestId("job-editor")).toBeVisible();
  const jobId = new URL(page.url()).pathname.split("/").at(-1) ?? "";
  await page.getByTestId("field-job-language").click();
  await page.getByTestId(`job-language-option-${language}`).click();
  await page.getByTestId("field-job-description").fill(ORIGINAL_DESCRIPTION);
  const saved = page.waitForResponse(
    (response) =>
      response.url() === new URL(`v1/business-units/${unitId}/jobs/${jobId}`, app.monitor.apiBase).toString() &&
      response.request().method() === "PATCH",
  );
  await page.getByTestId("job-save").click();
  expect((await saved).status()).toBe(200);
  await expect(page.getByTestId("job-save-status")).toBeVisible();
  return new URL(`v1/business-units/${unitId}/jobs/${jobId}/architect`, app.monitor.apiBase).toString();
}

/** Types the brief and asks for the proposal; returns the status of the answer. */
async function generate(app: AppDriver, architectUrl: string): Promise<number> {
  const { page } = app;
  await page.getByTestId("field-job-architect-brief").fill(BRIEF);
  const answered = page.waitForResponse(
    (response) => response.url() === architectUrl && response.request().method() === "POST",
  );
  await page.getByTestId("job-architect-generate").click();
  return (await answered).status();
}

test.describe("AI Job Architect (Community API with the fake provider)", () => {
  test("a recruiter drafts with AI, applies part of the proposal, then the rest, saves, reloads, and sees it", async ({
    app,
    page,
    account,
  }, testInfo) => {
    test.setTimeout(180_000);
    // The job is in the other language than the UI, so the proposal's language comes from the job.
    const jobLanguage = app.locale === "en-US" ? "pt-BR" : "en-US";
    const fixture = loadFixture(jobLanguage);
    expect(fixture.title).not.toBe(loadFixture(app.locale).title);
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
    const suffix = randomUUID().slice(0, 8);
    const unitId = await owner.createUnit(`Architect BR ${suffix}`);
    const recruiter = await owner.createUser("architect-recruiter", "member", [
      { business_unit_id: unitId, role: "recruiter" },
    ]);
    const title = `Platform role ${suffix}`;

    try {
      await signInAs(page, app.monitor.appOrigin, recruiter);
      app.signedIn();
      const architectUrl = await createDraft(app, unitId, title, jobLanguage);
      const jobUrl = architectUrl.replace(/\/architect$/, "");
      const apiRequests = [
        new URL("v1/countries", app.monitor.apiBase).toString(),
        new URL("v1/countries/BR/job-profile", app.monitor.apiBase).toString(),
        new URL(`v1/business-units/${unitId}/jobs`, app.monitor.apiBase).toString(),
        jobUrl,
        `${jobUrl}/approvals`,
        architectUrl,
        ...jobsListRequests(app.monitor),
      ];

      await test.step("Draft with AI opens a panel with a brief and no proposal", async () => {
        await page.getByTestId("job-architect-open").click();
        const panel = page.getByTestId("job-architect-panel");
        await expect(panel.getByRole("heading", { name: app.t("jobs.architect.title") })).toBeVisible();
        await expect(page.getByTestId("job-architect-proposal")).toHaveCount(0);
        await expect(page.getByTestId("job-architect-generate")).toBeDisabled();
      });

      await test.step("closing the panel aborts the request and drops its answer", async () => {
        let release: () => void = () => undefined;
        const released = new Promise<void>((resolve) => {
          release = resolve;
        });
        const held = page.waitForRequest((request) => request.url() === architectUrl && request.method() === "POST");
        await page.route(
          architectUrl,
          async (route) => {
            await released;
            await route.continue().catch(() => undefined);
          },
          { times: 1 },
        );
        await page.getByTestId("field-job-architect-brief").fill(BRIEF);
        await page.getByTestId("job-architect-generate").click();
        const request = await held;
        const canceled = page.waitForEvent("requestfailed", (failed) => failed === request);
        await page.keyboard.press("Escape");
        release();
        await canceled;
        await expect(page.getByTestId("job-architect-panel")).toHaveCount(0);
        await page.getByTestId("job-architect-open").click();
        await expect(page.getByTestId("job-architect-panel")).toBeVisible();
        await expect(page.getByTestId("job-architect-proposal")).toHaveCount(0);
      });

      await test.step("the proposal comes in the job's language, next to the current values, with the AI notice", async () => {
        expect(await generate(app, architectUrl)).toBe(200);
        const proposal = page.getByTestId("job-architect-proposal");
        await expect(proposal).toBeVisible();
        await expect(page.getByTestId("job-architect-ai-notice")).toHaveText(app.t("jobs.architect.proposal.notice"));
        await expect(page.getByTestId("job-architect-part-title-proposed")).toContainText(fixture.title);
        await expect(page.getByTestId("job-architect-part-title-current")).toContainText(title);
        await expect(page.getByTestId("job-architect-part-description-current")).toContainText(ORIGINAL_DESCRIPTION);
        const proposed = page.getByTestId("job-architect-part-criteria-proposed");
        for (const criterion of fixture.criteria) {
          await expect(proposed).toContainText(criterion.name);
        }
        await expect(page.getByTestId("job-architect-findings-summary")).toBeVisible();
        await expect(page.getByTestId("job-architect-generation")).toHaveText(
          app.t("jobs.architect.generation", { provider: "fake", model: "fake-model" }),
        );
        await app.expectGlobalCriteria("jobs.editor.pageTitle", { apiRequests });
      });

      await test.step("applying only the title changes only the title, and nothing is saved yet", async () => {
        for (const part of ["description", "criteria", "knockout", "scorecard"]) {
          await page.getByTestId(`field-job-architect-part-${part}`).click();
        }
        await expect(page.getByTestId("job-architect-apply")).toHaveText(
          app.t("jobs.architect.applySelected_one", { count: "1" }),
        );
        await page.getByTestId("job-architect-apply").click();
        await expect(page.getByTestId("job-architect-panel")).toHaveCount(0);
        await expect(page.getByTestId("field-job-title")).toHaveValue(fixture.title);
        await expect(page.getByTestId("field-job-description")).toHaveValue(ORIGINAL_DESCRIPTION);
        await expect(page.getByTestId("job-criteria-empty")).toBeVisible();
        await expect(page.getByTestId("job-ai-drafted-notice")).toHaveText(app.t("jobs.architect.applied"));
        // The job on the server is unchanged until the save.
        const stored = await page.request.get(jobUrl);
        expect(((await stored.json()) as { title: string }).title).toBe(title);
      });

      await test.step("applying all of a second proposal fills criteria, knockout questions, and the scorecard", async () => {
        await page.getByTestId("job-architect-open").click();
        // The panel keeps the proposal and the brief; asking again replaces the proposal.
        await expect(page.getByTestId("field-job-architect-brief")).toHaveValue(BRIEF);
        expect(await generate(app, architectUrl)).toBe(200);
        await expect(page.getByTestId("job-architect-apply")).toHaveText(app.t("jobs.architect.applyAll"));
        await page.getByTestId("job-architect-apply").click();
        await expect(page.getByTestId("job-architect-panel")).toHaveCount(0);
        for (const [index, criterion] of fixture.criteria.entries()) {
          await expect(page.getByTestId(`field-job-criterion-${index}-name`)).toHaveValue(criterion.name);
          await expect(page.getByTestId(`field-job-criterion-${index}-weight`)).toHaveValue(criterion.weight);
        }
        await expect(page.getByTestId("job-criteria-total")).toHaveText("100");
        await expect(page.getByTestId("job-criteria-total")).toHaveAttribute("data-balanced", "true");
        for (const [index, question] of fixture.knockout.entries()) {
          await expect(page.getByTestId(`field-job-knockout-${index}-question`)).toHaveValue(question);
        }
        for (const [index, name] of fixture.attributes.entries()) {
          await expect(page.getByTestId(`field-job-attribute-${index}-name`)).toHaveValue(name);
        }
        await expect(page.getByTestId("field-job-attribute-0-criterion")).toHaveText(fixture.criteria[0]?.name ?? "");
        await screenshot(page, `job-architect-applied-${testInfo.project.name}.png`, (name) =>
          testInfo.outputPath(name),
        );
      });

      await test.step("a normal save keeps it, and a reload shows it", async () => {
        const patched = page.waitForResponse(
          (response) => response.url() === jobUrl && response.request().method() === "PATCH",
        );
        await page.getByTestId("job-save").click();
        expect((await patched).status()).toBe(200);
        await expect(page.getByTestId("job-save-status")).toBeVisible();
        await expect(page.getByTestId("job-ai-drafted-notice")).toHaveCount(0);
        await page.reload();
        await expect(page.getByTestId("field-job-title")).toHaveValue(fixture.title);
        await expect(page.getByTestId("field-job-description")).not.toHaveValue(ORIGINAL_DESCRIPTION);
        for (const [index, criterion] of fixture.criteria.entries()) {
          await expect(page.getByTestId(`field-job-criterion-${index}-name`)).toHaveValue(criterion.name);
          await expect(page.getByTestId(`field-job-criterion-${index}-weight`)).toHaveValue(criterion.weight);
        }
        for (const [index, question] of fixture.knockout.entries()) {
          await expect(page.getByTestId(`field-job-knockout-${index}-question`)).toHaveValue(question);
        }
        await expect(page.getByTestId("job-criteria-total")).toHaveText("100");
        await app.expectGlobalCriteria("jobs.editor.pageTitle", { apiRequests });
      });

      await test.step("the Current column follows edits made while the panel was closed", async () => {
        await page.getByTestId("job-architect-open").click();
        expect(await generate(app, architectUrl)).toBe(200);
        await page.getByTestId("job-architect-cancel").click();
        await expect(page.getByTestId("job-architect-panel")).toHaveCount(0);
        await page.getByTestId("field-job-title").fill("Edited while closed");
        await page.getByTestId("field-job-criterion-0-must-have").click();
        await page.getByTestId("field-job-criterion-0-description").fill("Edited requirement");
        await page.getByTestId("field-job-knockout-0-answer").click();
        await page.getByTestId("job-knockout-0-answer-option-yes").click();
        await page.getByTestId("job-architect-open").click();
        await expect(page.getByTestId("job-architect-part-title-current")).toContainText("Edited while closed");
        const current = page.getByTestId("job-architect-part-criteria-current");
        await expect(current.getByTestId("job-architect-must-have")).toHaveCount(1);
        await expect(current.getByTestId("job-architect-item-note").first()).toHaveText("Edited requirement");
        const criteria = page.getByTestId("job-architect-part-criteria-proposed");
        await expect(criteria.getByTestId("job-architect-must-have")).toHaveCount(2);
        await expect(criteria.getByTestId("job-architect-item-note").first()).not.toBeEmpty();
        const scorecard = page.getByTestId("job-architect-part-scorecard-proposed");
        await expect(scorecard.getByTestId("job-architect-item-link").first()).toHaveText(
          app.t("jobs.architect.link", { name: fixture.criteria[0]?.name ?? "" }),
        );
        const knockout = page.getByTestId("job-architect-part-knockout");
        const currentQuestion = knockout
          .getByTestId("job-architect-part-knockout-current")
          .getByRole("listitem")
          .first();
        const proposedQuestion = knockout
          .getByTestId("job-architect-part-knockout-proposed")
          .getByRole("listitem")
          .first();
        await expect(currentQuestion).toContainText(fixture.knockout[0] ?? "");
        await expect(proposedQuestion).toContainText(fixture.knockout[0] ?? "");
        await expect(currentQuestion.getByText(app.t("jobs.disqualifyingAnswers.yes"), { exact: true })).toBeVisible();
        await expect(proposedQuestion.getByText(app.t("jobs.disqualifyingAnswers.no"), { exact: true })).toBeVisible();
        const viewport = page.viewportSize();
        if (!viewport) throw new Error("The comparison screenshots require a configured viewport.");
        for (const width of [1440, 1024, 768, 390]) {
          await page.setViewportSize({ ...viewport, width });
          await criteria.scrollIntoViewIfNeeded();
          await page.screenshot({ path: testInfo.outputPath(`job-architect-proposal-${width}.png`) });
          await knockout.evaluate((element) => element.scrollIntoView({ block: "center" }));
          await page.screenshot({ path: testInfo.outputPath(`job-architect-knockout-${width}.png`) });
        }
        await page.setViewportSize(viewport);
      });

      await test.step("an unsaved workplace change marks the report stale and disables Apply", async () => {
        await page.getByTestId("job-architect-cancel").click();
        await expect(page.getByTestId("job-architect-panel")).toHaveCount(0);
        await page.getByTestId("field-job-workplace-type").click();
        await page.getByTestId("job-workplace-type-option-remote").click();
        await page.getByTestId("job-architect-open").click();
        await expect(page.getByTestId("job-architect-unsaved-warning")).toHaveText(
          app.t("jobs.architect.unsavedContext"),
        );
        const stale = page.getByTestId("job-architect-stale");
        await expect(stale).toBeVisible();
        await expect(page.getByTestId("job-architect-apply")).toBeDisabled();
        await stale.evaluate((element) => element.scrollIntoView({ block: "center" }));
        await page.screenshot({
          path: testInfo.outputPath("job-architect-workplace-stale.png"),
          animations: "disabled",
        });
        await page.getByTestId("job-architect-cancel").click();
        await expect(page.getByTestId("job-architect-panel")).toHaveCount(0);
        await page.getByTestId("field-job-workplace-type").click();
        await page.getByTestId("job-workplace-type-option-onsite").click();
        await page.getByTestId("job-architect-open").click();
        await expect(stale).toHaveCount(0);
        await expect(page.getByTestId("job-architect-apply")).toBeEnabled();
      });

      await test.step("a change to pay marks the report stale and disables Apply", async () => {
        await page.getByTestId("job-architect-cancel").click();
        await expect(page.getByTestId("job-architect-panel")).toHaveCount(0);
        await page.getByTestId("field-job-salary-min").fill("1234");
        await page.getByTestId("job-architect-open").click();
        await expect(page.getByTestId("job-architect-unsaved-warning")).toHaveText(
          app.t("jobs.architect.unsavedContext"),
        );
        await expect(page.getByTestId("job-architect-apply")).toBeDisabled();
        expect(await generate(app, architectUrl)).toBe(200);
        await expect(page.getByTestId("job-architect-stale")).toBeVisible();
      });

      await test.step("a finding reads as its translated label, with the legal citation as written", async () => {
        const finding: ComplianceFinding = {
          code: "compliance.br.pay.range_recommended",
          rule_id: "br.pay.range_recommended",
          pointer: "/salary",
          severity: "warn",
          category: "pay",
          legal_reference: "Lei 14.611/2023",
        };
        await page.route(
          architectUrl,
          async (route) => {
            const response = await route.fetch();
            const body = (await response.json()) as { compliance: { findings: ComplianceFinding[] } };
            body.compliance.findings.push(finding);
            await route.fulfill({ response, json: body });
          },
          { times: 1 },
        );
        expect(await generate(app, architectUrl)).toBe(200);
        const shown = page.getByTestId("job-architect-general-finding").filter({ hasText: finding.legal_reference });
        await expect(shown).toContainText(app.t("jobs.workflow.rules.br.pay.range_recommended"));
        await expect(shown).not.toContainText(finding.rule_id);
        await shown.scrollIntoViewIfNeeded();
        await page.screenshot({ path: testInfo.outputPath("job-architect-finding-label.png"), animations: "disabled" });
      });
    } finally {
      await owner.archiveUnit(unitId);
      await owner.dispose();
    }
  });

  test("a 429 says when to try again and a 502 offers a retry that works", async ({ app, page, account }, testInfo) => {
    test.setTimeout(180_000);
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
    const suffix = randomUUID().slice(0, 8);
    const unitId = await owner.createUnit(`Architect Errors BR ${suffix}`);
    const recruiter = await owner.createUser("architect-errors", "member", [
      { business_unit_id: unitId, role: "recruiter" },
    ]);

    try {
      await signInAs(page, app.monitor.appOrigin, recruiter);
      app.signedIn();
      const architectUrl = await createDraft(app, unitId, `Errors role ${suffix}`, app.locale);
      const problem = (status: number, type: string, title: string, retryAfter = 30) => ({
        status,
        contentType: "application/problem+json",
        ...(status === 429 ? { headers: { "retry-after": String(retryAfter) } } : {}),
        body: JSON.stringify({ type: `urn:talvoro:problem:${type}`, title, status }),
      });
      await page.getByTestId("job-architect-open").click();

      await test.step("429 shows when to try again", async () => {
        app.monitor.expectErrorResponse({ url: architectUrl, status: 429 });
        await page.route(architectUrl, (route) => route.fulfill(problem(429, "rate-limited", "Rate Limited")), {
          times: 1,
        });
        expect(await generate(app, architectUrl)).toBe(429);
        const error = page.getByTestId("job-architect-error");
        await expect(error).toHaveAttribute("data-kind", "rate-limited");
        await expect(error).toHaveText(app.t("jobs.architect.errors.rateLimitedAfter_other", { count: "30" }));
        await screenshot(page, `job-architect-429-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
      });

      await test.step("a spent budget says when it renews", async () => {
        app.monitor.expectErrorResponse({ url: architectUrl, status: 429 });
        await page.route(
          architectUrl,
          (route) => route.fulfill(problem(429, "budget-exhausted", "Budget Exhausted", BUDGET_RETRY_AFTER)),
          {
            times: 1,
          },
        );
        expect(await generate(app, architectUrl)).toBe(429);
        const error = page.getByTestId("job-architect-error");
        await expect(error).toHaveAttribute("data-kind", "budget-exhausted");
        // The wait is a month-scale number of seconds: the panel shows the renewal date, never the seconds.
        const renewal = new Date(Date.now() + BUDGET_RETRY_AFTER * 1000);
        const day = new Intl.DateTimeFormat(app.locale, { dateStyle: "long" }).format(renewal);
        await expect(error).toContainText(day);
        await expect(error).not.toContainText(String(BUDGET_RETRY_AFTER));
      });

      await test.step("502 offers a retry, and the retry gives the proposal", async () => {
        app.monitor.expectErrorResponse({ url: architectUrl, status: 502 });
        await page.route(architectUrl, (route) => route.fulfill(problem(502, "upstream-failed", "Upstream Failed")), {
          times: 1,
        });
        expect(await generate(app, architectUrl)).toBe(502);
        const error = page.getByTestId("job-architect-error");
        await expect(error).toHaveAttribute("data-kind", "upstream");
        await expect(error).toContainText(app.t("jobs.architect.errors.upstream"));
        await screenshot(page, `job-architect-502-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
        const retried = page.waitForResponse(
          (response) => response.url() === architectUrl && response.request().method() === "POST",
        );
        await page.getByTestId("job-architect-retry").click();
        expect((await retried).status()).toBe(200);
        await expect(page.getByTestId("job-architect-proposal")).toBeVisible();
        await expect(page.getByTestId("job-architect-error")).toHaveCount(0);
      });
    } finally {
      await owner.archiveUnit(unitId);
      await owner.dispose();
    }
  });
});

test.describe("AI Job Architect without an LLM configuration (Enterprise API)", () => {
  // The Enterprise API in the E2E run has no LLM configuration, so every organization is "not configured".
  test.use({ baseURL: enterpriseAppOrigin() });

  test("not configured: an administrator gets the link to the AI settings, a recruiter is told to ask one", async ({
    app,
    page,
  }, testInfo) => {
    test.setTimeout(180_000);
    const account = enterpriseAccountFor(testInfo.project.name);
    const origin = app.monitor.appOrigin;
    expect(origin, "the Enterprise origin").toBe(enterpriseAppOrigin());
    const owner = await OwnerApi.signIn(origin, account);
    const suffix = randomUUID().slice(0, 8);
    const unitId = await owner.createUnit(`Architect Unconfigured ${suffix}`);
    const recruiter = await owner.createUser("architect-plain", "member", [
      { business_unit_id: unitId, role: "recruiter" },
    ]);
    const admin = await owner.createUser("architect-admin", "admin");

    try {
      await test.step("a recruiter is told to ask an administrator", async () => {
        await signInAs(page, origin, recruiter);
        app.signedIn();
        const architectUrl = await createDraft(app, unitId, `Unconfigured role ${suffix}`, app.locale);
        await page.getByTestId("job-architect-open").click();
        app.monitor.expectErrorResponse({ url: architectUrl, status: 409 });
        expect(await generate(app, architectUrl)).toBe(409);
        const error = page.getByTestId("job-architect-error");
        await expect(error).toHaveAttribute("data-kind", "not-configured");
        await expect(error).toContainText(app.t("jobs.architect.errors.notConfigured"));
        await expect(page.getByTestId("job-architect-ask-admin")).toHaveText(
          app.t("jobs.architect.errors.notConfiguredAsk"),
        );
        await expect(page.getByTestId("job-architect-settings-link")).toHaveCount(0);
        await expect(page.getByTestId("job-architect-proposal")).toHaveCount(0);
      });

      await test.step("an administrator gets the link to /settings/ai", async () => {
        await signInAs(page, origin, admin);
        await page.goto("/jobs");
        await page.getByTestId("job-create").click();
        const title = `Unconfigured admin role ${suffix}`;
        await page.getByTestId("field-job-create-title").fill(title);
        await page.getByTestId("job-create-submit").click();
        await expect(page.getByTestId("job-editor")).toBeVisible();
        await page.getByTestId("job-architect-open").click();
        await page.getByTestId("field-job-architect-brief").fill(BRIEF);
        app.monitor.expectErrorResponse({ url: /\/architect$/, status: 409 });
        await page.getByTestId("job-architect-generate").click();
        const link = page.getByTestId("job-architect-settings-link");
        await expect(link).toHaveText(app.t("jobs.architect.errors.notConfiguredLink"));
        await expect(link).toHaveAttribute("href", "/settings/ai");
        await expect(page.getByTestId("job-architect-ask-admin")).toHaveCount(0);
        await screenshot(page, `job-architect-not-configured-${testInfo.project.name}.png`, (name) =>
          testInfo.outputPath(name),
        );
        // The settings page reads the organization's configuration: there is none (`404`).
        app.monitor.expectErrorResponse({
          url: new URL("v1/llm-credentials", app.monitor.apiBase).toString(),
          status: 404,
        });
        await link.click();
        await expect(page).toHaveURL("/settings/ai");
        await expect(page.getByTestId("page-settings-ai")).toBeVisible();
      });
    } finally {
      await owner.archiveUnit(unitId);
      await owner.dispose();
    }
  });
});
