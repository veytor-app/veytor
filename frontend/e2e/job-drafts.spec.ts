/**
 * Job drafts (job requisitions spec §9 S5), against the real API through the one-origin static
 * server, with real users: an owner arranges a BR business unit with a recruiter and an interviewer
 * (`support/team-api.ts`); no permission is stubbed.
 *
 * - **Recruiter:** the empty jobs list; "New job"; the editor of the draft: the `clt` contract type
 *   from the BR job profile, a BRL salary range per month, openings, three criteria weighted 50,
 *   30, and 30 whose total of 110 is normalized to 46, 27, and 27, eight thousand typed with the
 *   locale's thousands separator refused on its field, a server validation error shown on its
 *   field, a knockout question, and a scorecard attribute linked to a criterion; saved,
 *   reloaded, and every value read back; then the list with the job and its status filter.
 * - **Interviewer:** the same job read-only, and no "New job".
 *
 * Runs in every project: `en-US` and `pt-BR`, Light and Dark.
 */
import type { Locator, Page } from "@playwright/test";

import enSubdivisions from "../src/locales/subdivision-names/en-US/BR.json" with { type: "json" };
import ptSubdivisions from "../src/locales/subdivision-names/pt-BR/BR.json" with { type: "json" };
import { type AppDriver, expect, test } from "./support/app-test";
import { jobsListRequests } from "./support/jobs-list";
import { OwnerApi, signInAs } from "./support/team-api";
import { randomUUID } from "node:crypto";

const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/;

const SUBDIVISION_NAMES = { "en-US": enSubdivisions, "pt-BR": ptSubdivisions };

/** The draft the recruiter writes. Names and texts are the organization's own content. */
const DRAFT = {
  city: "Campinas",
  subdivision: "BR-SP",
  salaryMin: "8000",
  salaryMax: "12000.50",
  /** Two billion reais is 2 * 10^11 cents, above the API's limit of 10^11 minor units. */
  salaryTooLarge: "2000000000",
  description: "Build the hiring tools our recruiters use every day.\n\n- Ship weekly\n- Own quality",
  openingDates: ["2027-02-01", "2027-03-15"],
  criteria: [
    { name: "TypeScript", weight: "50", normalized: "46", mustHave: true },
    { name: "Customer focus", weight: "30", normalized: "27", mustHave: false },
    { name: "Written communication", weight: "30", normalized: "27", mustHave: false },
  ],
  question: "Do you have the right to work in Brazil?",
  attribute: "Technical depth",
} as const;

/** The API URLs a scenario makes the page call, besides the session check and the readiness probe. */
class ApiCalls {
  readonly urls = new Set<string>();

  constructor(private readonly app: AppDriver) {}

  add(path: string): string {
    const url = new URL(path, this.app.monitor.apiBase).toString();
    this.urls.add(url);
    return url;
  }

  /** Every declared call, and the jobs list requests the page sent (one per unit and filter). */
  list(): string[] {
    return [...this.urls, ...jobsListRequests(this.app.monitor)];
  }
}

async function screenshot(page: Page, name: string, outputPath: (name: string) => string): Promise<void> {
  await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await page.screenshot({ path: outputPath(name), fullPage: true });
}

/** Picks an option of a Radix select by its test ID. */
async function choose(page: Page, triggerTestId: string, optionTestId: string): Promise<void> {
  await page.getByTestId(triggerTestId).click();
  const option = page.getByTestId(optionTestId);
  await option.scrollIntoViewIfNeeded();
  await option.click();
  await expect(option).toBeHidden();
}

/**
 * Clicks "Save draft" and returns the statuses of the answers: `PATCH` alone, or `PATCH` then
 * `PUT …/openings` when `openings` says the openings changed and the content is valid.
 */
async function save(app: AppDriver, jobUrl: string, { openings = false } = {}): Promise<number[]> {
  const { page } = app;
  const answered = (method: string, url: string) =>
    page.waitForResponse((response) => response.url() === url && response.request().method() === method);
  const patched = answered("PATCH", jobUrl);
  const put = openings ? answered("PUT", `${jobUrl}/openings`) : null;
  await page.getByTestId("job-save").click();
  return put ? [(await patched).status(), (await put).status()] : [(await patched).status()];
}

/** The pay as the page must show it: the browser's own `Intl`, in the UI locale and BRL. */
async function expectedSalary(app: AppDriver): Promise<string> {
  const amount = await app.page.evaluate(
    ({ locale, min, max }) =>
      new Intl.NumberFormat(locale, {
        style: "currency",
        currency: "BRL",
        minimumFractionDigits: 2,
        maximumFractionDigits: 2,
      }).formatRange(min, max),
    { locale: app.locale, min: "8000.00", max: "12000.50" } as const,
  );
  return app.t("jobs.salaryPerPeriod.month", { amount });
}

/** Every value of the draft, read back from the editor. */
async function expectDraftInEditor(app: AppDriver, title: string): Promise<void> {
  const { page } = app;
  await expect(page.getByTestId("page-job")).toHaveAttribute("data-editable", "true");
  await expect(page.getByTestId("job-heading")).toHaveText(title);
  await expect(page.getByTestId("job-status")).toHaveText(app.t("jobs.statuses.draft"));
  await expect(page.getByTestId("field-job-title")).toHaveValue(title);
  await expect(page.getByTestId("field-job-language")).toHaveText(app.t("jobs.languages.pt-BR"));
  await expect(page.getByTestId("field-job-contract-type")).toHaveText(app.t("jobs.contractTypes.br.clt"));
  await expect(page.getByTestId("field-job-contract-type")).toHaveAttribute("data-pack", "br");
  await expect(page.getByTestId("field-job-workplace-type")).toHaveText(app.t("jobs.workplaceTypes.hybrid"));
  await expect(page.getByTestId("field-job-country")).toHaveText(app.t("common.countries.BR"));
  await expect(page.getByTestId("field-job-subdivision")).toHaveText(
    SUBDIVISION_NAMES[app.locale].names[DRAFT.subdivision],
  );
  await expect(page.getByTestId("field-job-city")).toHaveValue(DRAFT.city);
  await expect(page.getByTestId("field-job-salary-min")).toHaveValue(DRAFT.salaryMin);
  await expect(page.getByTestId("field-job-salary-max")).toHaveValue(DRAFT.salaryMax);
  await expect(page.getByTestId("field-job-currency")).toHaveText("BRL");
  await expect(page.getByTestId("field-job-salary-period")).toHaveText(app.t("jobs.salaryPeriods.month"));
  await expect(page.getByTestId("field-job-description")).toHaveValue(DRAFT.description);
  for (const [index, date] of DRAFT.openingDates.entries()) {
    await expect(page.getByTestId(`field-job-opening-${index}-date`)).toHaveValue(date);
  }
  await expect(page.getByTestId("job-openings").getByRole("listitem")).toHaveCount(DRAFT.openingDates.length);
  for (const [index, criterion] of DRAFT.criteria.entries()) {
    await expect(page.getByTestId(`field-job-criterion-${index}-name`)).toHaveValue(criterion.name);
    await expect(page.getByTestId(`field-job-criterion-${index}-weight`)).toHaveValue(criterion.normalized);
    const mustHave = page.getByTestId(`field-job-criterion-${index}-must-have`);
    await expect(mustHave).toHaveAttribute("data-state", criterion.mustHave ? "checked" : "unchecked");
  }
  await expect(page.getByTestId("job-criteria-total")).toHaveText("100");
  await expect(page.getByTestId("field-job-knockout-0-question")).toHaveValue(DRAFT.question);
  await expect(page.getByTestId("field-job-knockout-0-answer")).toHaveText(app.t("jobs.disqualifyingAnswers.no"));
  await expect(page.getByTestId("field-job-attribute-0-name")).toHaveValue(DRAFT.attribute);
  await expect(page.getByTestId("field-job-attribute-0-criterion")).toHaveText(DRAFT.criteria[0].name);
}

/** The jobs table row of the job with `jobId`. */
function jobRow(page: Page, jobId: string): Locator {
  return page.getByTestId(`job-row-${jobId}`);
}

test.describe("Job drafts", () => {
  test("a recruiter in a BR unit creates a draft, normalizes its weights, saves, reloads, and sees every value; an interviewer sees it read-only", async ({
    app,
    page,
    account,
  }, testInfo) => {
    test.setTimeout(180_000);
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
    const suffix = randomUUID().slice(0, 8);
    // Named to sort after the organization's own unit, so the owner's default unit never changes.
    const unitId = await owner.createUnit(`Workforce BR ${suffix}`);
    const recruiter = await owner.createUser("jobs-recruiter", "member", [
      { business_unit_id: unitId, role: "recruiter" },
    ]);
    const interviewer = await owner.createUser("jobs-interviewer", "member", [
      { business_unit_id: unitId, role: "interviewer" },
    ]);
    const title = `Senior Frontend Engineer ${suffix}`;
    const calls = new ApiCalls(app);
    calls.add("v1/countries");
    calls.add("v1/countries/BR/job-profile");
    const createUrl = calls.add(`v1/business-units/${unitId}/jobs`);

    try {
      await test.step("the recruiter sees the unit's empty jobs list and New job", async () => {
        await signInAs(page, app.monitor.appOrigin, recruiter);
        app.signedIn();
        await app.open("/jobs");
        const root = page.getByTestId("page-jobs");
        await expect(root.getByRole("heading", { level: 1 })).toHaveText(app.t("nav.jobs"));
        await expect(page.getByTestId("nav-jobs")).toHaveAttribute("aria-current", "page");
        // AC 1: the empty state, the status filter, and New job for `jobs.manage`.
        const empty = page.getByTestId("empty-state");
        await expect(empty.getByRole("heading")).toHaveText(app.t("jobs.empty.title"));
        await expect(empty).toContainText(app.t("jobs.empty.descriptionManage"));
        await expect(page.getByTestId("jobs-status-filter")).toHaveText(app.t("jobs.filter.all"));
        await expect(page.getByTestId("job-create")).toHaveText(app.t("jobs.newJob"));
        await app.expectGlobalCriteria("nav.jobs", { apiRequests: calls.list() });
        await screenshot(page, `jobs-empty-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
      });

      let jobUrl = "";
      await test.step("New job creates a draft with a title and opens it in the editor", async () => {
        await page.getByTestId("job-create").click();
        const dialog = page.getByTestId("job-create-dialog");
        await expect(dialog.getByRole("heading")).toHaveText(app.t("jobs.create.title"));
        await page.getByTestId("field-job-create-title").fill(title);
        const created = page.waitForResponse(
          (response) => response.url() === createUrl && response.request().method() === "POST",
        );
        await page.getByTestId("job-create-submit").click();
        expect((await created).status()).toBe(201);
        await expect(page).toHaveURL(new RegExp(`/jobs/${UUID.source}$`));
        const jobId = new URL(page.url()).pathname.split("/").at(-1) ?? "";
        jobUrl = calls.add(`v1/business-units/${unitId}/jobs/${jobId}`);
        calls.add(`v1/business-units/${unitId}/jobs/${jobId}/openings`);
        calls.add(`v1/business-units/${unitId}/jobs/${jobId}/approvals`);
        await expect(page.getByTestId("job-editor")).toBeVisible();
        await expect(page.getByTestId("field-job-title")).toHaveValue(title);
        // The job takes the unit's country and currency (spec §5.1).
        await expect(page.getByTestId("field-job-country")).toHaveText(app.t("common.countries.BR"));
        await expect(page.getByTestId("field-job-currency")).toHaveText("BRL");
        await expect(page.getByTestId("job-status")).toHaveText(app.t("jobs.statuses.draft"));
      });

      await test.step("the recruiter fills in the draft", async () => {
        await choose(page, "field-job-language", "job-language-option-pt-BR");
        // AC 2: the contract types of the BR pack, from the job profile, named in the UI locale.
        await page.getByTestId("field-job-contract-type").click();
        for (const id of ["clt", "pj", "temporary", "internship", "apprentice"]) {
          await expect(page.getByTestId(`job-contract-type-option-${id}`)).toHaveText(
            app.t(`jobs.contractTypes.br.${id}`),
          );
        }
        await page.keyboard.press("Escape");
        await expect(page.getByTestId("job-contract-type-options")).toBeHidden();
        await expect(page.getByTestId("field-job-contract-type")).toBeFocused();
        await choose(page, "field-job-contract-type", "job-contract-type-option-clt");
        await choose(page, "field-job-workplace-type", "job-workplace-type-option-hybrid");
        await choose(page, "field-job-subdivision", `job-subdivision-option-${DRAFT.subdivision}`);
        await page.getByTestId("field-job-city").fill(DRAFT.city);
        await page.getByTestId("field-job-salary-min").fill(DRAFT.salaryMin);
        await page.getByTestId("field-job-salary-max").fill(DRAFT.salaryTooLarge);
        await choose(page, "field-job-salary-period", "job-salary-period-option-month");
        await page.getByTestId("field-job-description").fill(DRAFT.description);

        await page.getByTestId("job-opening-add").click();
        for (const [index, date] of DRAFT.openingDates.entries()) {
          await page.getByTestId(`field-job-opening-${index}-date`).fill(date);
        }

        for (const [index, criterion] of DRAFT.criteria.entries()) {
          await page.getByTestId("job-criterion-add").click();
          await page.getByTestId(`field-job-criterion-${index}-name`).fill(criterion.name);
          await page.getByTestId(`field-job-criterion-${index}-weight`).fill(criterion.weight);
          if (criterion.mustHave) {
            await page.getByTestId(`field-job-criterion-${index}-must-have`).click();
          }
        }

        await page.getByTestId("job-knockout-add").click();
        await page.getByTestId("field-job-knockout-0-question").fill(DRAFT.question);
        await choose(page, "field-job-knockout-0-answer", "job-knockout-0-answer-option-no");

        await page.getByTestId("job-attribute-add").click();
        await page.getByTestId("field-job-attribute-0-name").fill(DRAFT.attribute);
        await choose(page, "field-job-attribute-0-criterion", "job-attribute-0-criterion-option-0");
        await expect(page.getByTestId("field-job-attribute-0-criterion")).toHaveText(DRAFT.criteria[0].name);
      });

      await test.step("the weights total 110 and Normalize to 100 makes them 46, 27, and 27", async () => {
        // AC 2: the live total, and the §5.3 rule.
        const total = page.getByTestId("job-criteria-total");
        await expect(total).toHaveText("110");
        await expect(total).toHaveAttribute("data-balanced", "false");
        await screenshot(page, `job-editor-total-110-${testInfo.project.name}.png`, (name) =>
          testInfo.outputPath(name),
        );
        await page.getByTestId("job-criteria-normalize").click();
        for (const [index, criterion] of DRAFT.criteria.entries()) {
          await expect(page.getByTestId(`field-job-criterion-${index}-weight`)).toHaveValue(criterion.normalized);
        }
        await expect(total).toHaveText("100");
        await expect(total).toHaveAttribute("data-balanced", "true");
      });

      await test.step("eight thousand typed with the locale's thousands separator is refused on its field, never saved as 8", async () => {
        // `8.000` in pt-BR, `8,000` in en-US: more decimals than BRL has, so the editor refuses it
        // before any request, instead of reading it as 8 BRL.
        const typed = app.locale === "pt-BR" ? "8.000" : "8,000";
        const salaryMin = page.getByTestId("field-job-salary-min");
        const requestsBefore = app.monitor.apiRequests().length;
        await salaryMin.fill(typed);
        await page.getByTestId("job-save").click();
        await expect(page.getByTestId("field-job-salary-min-error")).toHaveText(
          app.t("jobs.editor.validation.amountFormat"),
        );
        await expect(salaryMin).toHaveAttribute("aria-invalid", "true");
        await expect(salaryMin).toHaveValue(typed);
        expect(app.monitor.apiRequests()).toHaveLength(requestsBefore);
        await salaryMin.fill(DRAFT.salaryMin);
        await expect(page.getByTestId("field-job-salary-min-error")).toHaveCount(0);
      });

      await test.step("a server validation error shows on its field, translated", async () => {
        // AC 3: the browser cannot know the API's limit; the API answers `salary.out_of_range`.
        app.monitor.expectErrorResponse({ url: jobUrl, status: 422 });
        expect(await save(app, jobUrl)).toEqual([422]);
        const error = page.getByTestId("field-job-salary-max-error");
        await expect(error).toHaveText(app.t("errors.fields.salary.out_of_range"));
        await expect(page.getByTestId("field-job-salary-max")).toHaveAttribute("aria-invalid", "true");
        await expect(page.getByTestId("field-job-salary-max")).toBeFocused();
        await expect(page.getByTestId("job-save-error")).toHaveText(app.t("jobs.editor.errors.invalid"));
        await app.expectGlobalCriteria("jobs.editor.pageTitle", { apiRequests: calls.list() });
        await screenshot(page, `job-editor-server-error-${testInfo.project.name}.png`, (name) =>
          testInfo.outputPath(name),
        );
      });

      await test.step("the recruiter fixes the salary and saves", async () => {
        await page.getByTestId("field-job-salary-max").fill(DRAFT.salaryMax);
        expect(await save(app, jobUrl, { openings: true })).toEqual([200, 200]);
        await expect(page.getByTestId("job-save-status")).toHaveText(app.t("jobs.editor.saved"));
        await expect(page.getByTestId("job-save-error")).toHaveCount(0);
        await expect(page.getByTestId("field-job-salary-max-error")).toHaveCount(0);
      });

      await test.step("after a reload the editor shows every saved value", async () => {
        const reloaded = page.waitForResponse(
          (response) => response.url() === jobUrl && response.request().method() === "GET",
        );
        await page.reload();
        expect((await reloaded).status()).toBe(200);
        await expectDraftInEditor(app, title);
        await app.expectGlobalCriteria("jobs.editor.pageTitle", { apiRequests: calls.list() });
        await screenshot(page, `job-editor-saved-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
      });

      const jobId = jobUrl.split("/").at(-1) ?? "";
      await test.step("the list shows the job with its status, headcount, location, and pay", async () => {
        await page.getByTestId("job-back").click();
        await expect(page).toHaveURL("/jobs");
        const row = jobRow(page, jobId);
        await expect(row.getByTestId("job-row-title")).toHaveText(title);
        await expect(row.getByTestId("job-row-status")).toHaveText(app.t("jobs.statuses.draft"));
        await expect(row.getByTestId("job-row-headcount")).toHaveText("2");
        await expect(row.getByTestId("job-row-location-city")).toHaveText(DRAFT.city);
        await expect(row.getByTestId("job-row-location-subdivision")).toHaveText(
          SUBDIVISION_NAMES[app.locale].names[DRAFT.subdivision],
        );
        await expect(row.getByTestId("job-row-location-country")).toHaveText(app.t("common.countries.BR"));
        // AC 1: the pay with `Intl`, in the job's currency and the UI locale.
        await expect(row.getByTestId("job-row-salary")).toHaveText(await expectedSalary(app));
        await expect(page.getByTestId("jobs-table").getByRole("columnheader")).toHaveText([
          app.t("jobs.columns.title"),
          app.t("jobs.columns.status"),
          app.t("jobs.columns.headcount"),
          app.t("jobs.columns.location"),
          app.t("jobs.columns.salary"),
        ]);
        await app.expectGlobalCriteria("nav.jobs", { apiRequests: calls.list() });
        await screenshot(page, `jobs-list-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
      });

      await test.step("the status filter narrows the list and lives in the URL", async () => {
        await choose(page, "jobs-status-filter", "jobs-status-option-open");
        await expect(page).toHaveURL("/jobs?status=open");
        const empty = page.getByTestId("empty-state");
        await expect(empty.getByRole("heading")).toHaveText(app.t("jobs.emptyFiltered.title"));
        await expect(jobRow(page, jobId)).toHaveCount(0);
        await choose(page, "jobs-status-filter", "jobs-status-option-draft");
        await expect(page).toHaveURL("/jobs?status=draft");
        await expect(jobRow(page, jobId)).toBeVisible();
        await choose(page, "jobs-status-filter", "jobs-status-option-all");
        await expect(page).toHaveURL("/jobs");
        await expect(jobRow(page, jobId)).toBeVisible();
        await app.expectGlobalCriteria("nav.jobs", { apiRequests: calls.list() });
      });

      await test.step("an interviewer sees the job read-only and no New job", async () => {
        await signInAs(page, app.monitor.appOrigin, interviewer);
        await app.open("/jobs");
        await expect(jobRow(page, jobId).getByTestId("job-row-title")).toHaveText(title);
        await expect(page.getByTestId("job-create")).toHaveCount(0);
        await app.expectGlobalCriteria("nav.jobs", { apiRequests: calls.list() });

        await jobRow(page, jobId).getByTestId("job-row-title").click();
        await expect(page).toHaveURL(`/jobs/${jobId}`);
        const root = page.getByTestId("page-job");
        await expect(root).toHaveAttribute("data-editable", "false");
        await expect(page.getByTestId("job-heading")).toHaveText(title);
        await expect(root).toContainText(app.t("jobs.editor.readOnlyNoPermission"));
        await expect(page.getByTestId("job-details")).toBeVisible();
        await expect(page.getByTestId("job-editor")).toHaveCount(0);
        await expect(page.getByTestId("job-save")).toHaveCount(0);
        await expect(root.locator("input, textarea, select, [role='combobox'], [role='checkbox']")).toHaveCount(0);
        await expect(page.getByTestId("job-details-contract-type")).toHaveText(app.t("jobs.contractTypes.br.clt"));
        await expect(page.getByTestId("job-details-language")).toHaveText(app.t("jobs.languages.pt-BR"));
        await expect(page.getByTestId("job-details-workplace-type")).toHaveText(app.t("jobs.workplaceTypes.hybrid"));
        await expect(page.getByTestId("job-details-salary")).toHaveText(await expectedSalary(app));
        await expect(page.getByTestId("job-details-headcount")).toHaveText("2");
        await expect(page.getByTestId("job-details-description-text")).toHaveText(DRAFT.description);
        for (const [index, date] of DRAFT.openingDates.entries()) {
          await expect(page.getByTestId(`job-details-opening-${index}-date`)).toHaveText(date);
        }
        for (const [index, criterion] of DRAFT.criteria.entries()) {
          await expect(page.getByTestId(`job-details-criterion-${index}`)).toContainText(criterion.name);
          await expect(page.getByTestId(`job-details-criterion-${index}-weight`)).toHaveText(criterion.normalized);
        }
        await expect(page.getByTestId("job-details-knockout-0")).toContainText(DRAFT.question);
        await expect(page.getByTestId("job-details-attribute-0-criterion")).toHaveText(DRAFT.criteria[0].name);
        await app.expectGlobalCriteria("jobs.editor.pageTitle", { apiRequests: calls.list() });
        await screenshot(page, `job-read-only-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
      });
    } finally {
      await owner.archiveUnit(unitId);
      await owner.dispose();
    }
  });

  test("after a lost answer the editor reopens on a fresh read, and a cleared salary names the currency it stored", async ({
    app,
    page,
    account,
  }, testInfo) => {
    const owner = await OwnerApi.signIn(app.monitor.appOrigin, account);
    const suffix = randomUUID().slice(0, 8);
    const unitId = await owner.createUnit(`Workforce BR ${suffix}`);
    const recruiter = await owner.createUser("jobs-lost-answer", "member", [
      { business_unit_id: unitId, role: "recruiter" },
    ]);
    const title = `Data Engineer ${suffix}`;

    try {
      await signInAs(page, app.monitor.appOrigin, recruiter);
      app.signedIn();
      await app.open("/jobs");
      await page.getByTestId("job-create").click();
      await page.getByTestId("field-job-create-title").fill(title);
      await page.getByTestId("job-create-submit").click();
      await expect(page.getByTestId("job-editor")).toBeVisible();
      const jobId = new URL(page.url()).pathname.split("/").at(-1) ?? "";
      const jobUrl = new URL(`v1/business-units/${unitId}/jobs/${jobId}`, app.monitor.apiBase).toString();
      app.monitor.expectFailedRequest(jobUrl);
      const saveError = page.getByTestId("job-save-error");

      /** The next save gets no answer: stored by the API first, or never sent to it. */
      const loseSave = async (stored: boolean) => {
        await page.route(jobUrl, async (route) => {
          if (route.request().method() !== "PATCH") return route.fallback();
          if (stored) await route.fetch();
          await route.abort();
        });
        await page.getByTestId("job-save").click();
        await expect(saveError).toHaveText(app.t("jobs.editor.errors.unconfirmed"));
        await page.unroute(jobUrl);
      };

      for (const [stored, currency] of [
        [true, "EUR"],
        [false, "GBP"],
      ] as const) {
        await test.step(`a new currency whose save ${stored ? "was" : "was not"} stored`, async () => {
          await page.getByTestId("field-job-salary-min").fill("100");
          await page.getByTestId("field-job-salary-max").fill("200");
          await choose(page, "field-job-salary-period", "job-salary-period-option-month");
          await choose(page, "field-job-currency", `job-currency-option-${currency}`);
          await loseSave(stored);
          await page.getByTestId("field-job-salary-min").fill("");
          await page.getByTestId("field-job-salary-max").fill("");
          await choose(page, "field-job-salary-period", "job-salary-period-option-none");
          const patched = page.waitForResponse(
            (response) => response.url() === jobUrl && response.request().method() === "PATCH",
          );
          await page.getByTestId("job-save").click();
          const response = await patched;
          expect(response.status()).toBe(200);
          expect(response.request().postDataJSON()).toMatchObject({ currency, salary_min_cents: null });
          await expect(page.getByTestId("job-save-status")).toBeVisible();
          await expect(page.getByTestId("field-job-currency-error")).toHaveCount(0);

          // A job without a salary names no currency when read. A salary sent without one takes the
          // stored currency, so the job read back with it shows what is stored.
          const patchSalary = async (cents: number | null) => {
            const written = await page.request.patch(jobUrl, {
              headers: { Origin: app.monitor.appOrigin },
              data: {
                salary_min_cents: cents,
                salary_max_cents: cents,
                salary_period: cents === null ? null : "month",
              },
            });
            expect(written.status()).toBe(200);
          };
          await patchSalary(10_000);
          const read = await page.request.get(jobUrl);
          expect(await read.json()).toMatchObject({ salary: { currency } });
          await patchSalary(null);
        });
      }

      await test.step("reopened during an outage, the editor does not start from the old job", async () => {
        const renamed = `${title} II`;
        await page.getByTestId("field-job-title").fill(renamed);
        await page.route(jobUrl, async (route) => {
          if (route.request().method() === "PATCH") await route.fetch();
          await route.abort();
        });
        await page.getByTestId("job-save").click();
        await expect(saveError).toHaveText(app.t("jobs.editor.errors.unconfirmed"));
        await page.getByTestId("job-back").click();
        // The page cannot know that the save was stored, so it asks before it drops the edits.
        await page.getByTestId("job-leave-confirm").click();
        await page.getByTestId(`job-row-${jobId}`).getByTestId("job-row-title").click();
        await expect(page.getByTestId("job-error")).toBeVisible();
        await expect(page.getByTestId("job-editor")).toHaveCount(0);
        await screenshot(page, `job-reopen-outage-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
        await page.unroute(jobUrl);
        await page.getByTestId("job-error").getByRole("button").click();
        await expect(page.getByTestId("field-job-title")).toHaveValue(renamed);
      });

      await test.step("reopened offline, the page says that the connection is missing", async () => {
        const renamed = `${title} III`;
        await page.getByTestId("field-job-title").fill(renamed);
        // The API stores the save, and the connection drops before its answer.
        await page.route(jobUrl, async (route) => {
          if (route.request().method() !== "PATCH") return route.fallback();
          await route.fetch();
          await page.context().setOffline(true);
          await route.abort();
        });
        await page.getByTestId("job-save").click();
        await expect(saveError).toHaveText(app.t("jobs.editor.errors.unconfirmed"));
        await page.unroute(jobUrl);
        await page.getByTestId("job-back").click();
        // The page cannot know that the save was stored, so it asks before it drops the edits.
        await page.getByTestId("job-leave-confirm").click();
        await page.getByTestId(`job-row-${jobId}`).getByTestId("job-row-title").click();
        await expect(page.getByTestId("job-offline")).toHaveText(app.t("jobs.editor.offline"));
        await expect(page.getByTestId("job-editor")).toHaveCount(0);
        await screenshot(page, `job-reopen-offline-${testInfo.project.name}.png`, (name) => testInfo.outputPath(name));
        await page.context().setOffline(false);
        await expect(page.getByTestId("field-job-title")).toHaveValue(renamed);
      });
    } finally {
      await owner.archiveUnit(unitId);
      await owner.dispose();
    }
  });
});
