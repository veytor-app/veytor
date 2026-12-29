// The live Fast Apply journeys' shared steps: a job the owner opens through the API, the anonymous
// visitor's browser, the application form, and what the recruiter sees.

import type { Browser, Page, TestInfo } from "@playwright/test";

import type { components } from "../../src/lib/api-types.gen";
import { STORAGE_KEYS } from "../../src/lib/preferences";
import { type AppDriver, expect } from "./app-test";
import { useOwnClientAddress as sendFromOwnAddress } from "./client-address";
import { emailedConfirmationLink } from "./mailpit";
import type { OwnerApi } from "./team-api";
import { randomUUID } from "node:crypto";

type Schema = components["schemas"];

export const SALARY = { min: 80_000, max: 100_000 };
const CITY = "Denver";

function api(app: AppDriver, path: string): string {
  return new URL(path, app.monitor.apiBase).toString();
}

/** A new business unit that is the signed-in owner's active one. */
export async function createActiveUnit(app: AppDriver, owner: OwnerApi): Promise<string> {
  const unit = await owner.createUnit(`Product ${randomUUID().slice(0, 8)}`, { countryCode: "US" });
  await app.open("/jobs");
  const me: Schema["Me"] = await (await app.page.request.get(api(app, "v1/me"))).json();
  await app.page.evaluate(({ key, value }) => localStorage.setItem(key, value), {
    key: `${STORAGE_KEYS.activeBusinessUnit}.${me.user?.id}`,
    value: unit,
  });
  return unit;
}

export type OpenJob = { id: string; title: string; question: string };

/** A job open for applications, with one knockout question whose disqualifying answer is "no". */
export async function createOpenJob(
  app: AppDriver,
  unit: string,
  title: string,
  criteria: { name: string; weight: number }[] = [{ name: "Engineering", weight: 100 }],
  subdivision = "US-CO",
): Promise<OpenJob> {
  const headers = { Origin: app.monitor.appOrigin };
  const jobs = api(app, `v1/business-units/${unit}/jobs`);
  const created = await app.page.request.post(jobs, { headers, data: { title } });
  expect(created.status(), "create the job").toBe(201);
  const { id }: Schema["JobBody"] = await created.json();
  const question = "Can you work in Colorado?";
  const data: Schema["UpdateJob"] = {
    description: "Build accessible software.",
    contract_type: "full_time",
    location_city: CITY,
    location_subdivision_code: subdivision,
    salary_min_cents: SALARY.min * 100,
    salary_max_cents: SALARY.max * 100,
    salary_period: "year",
    requirements_json: { criteria },
    knockout_questions: [{ question, disqualifying_answer: "no" }],
  };
  expect((await app.page.request.patch(`${jobs}/${id}`, { headers, data })).status(), "complete the job").toBe(200);
  const submitted = await app.page.request.post(`${jobs}/${id}/submit`, { headers });
  expect(submitted.status(), "submit the job").toBe(200);
  const job: Schema["JobBody"] = await submitted.json();
  const approved = await app.page.request.post(`${jobs}/${id}/approve`, {
    headers,
    data: { approval_id: job.pending_approval?.id },
  });
  expect(approved.status(), "approve the job").toBe(200);
  return { id, title, question };
}

/**
 * Publishes a generated career site for the unit and returns its public path. With `edit`, what is
 * published is a saved revision of the edited document.
 */
export async function publishSite(
  app: AppDriver,
  unit: string,
  edit?: (document: Schema["CareerSiteDocument"]) => Schema["CareerSiteDocument"],
): Promise<string> {
  const headers = { Origin: app.monitor.appOrigin };
  const site = api(app, `v1/business-units/${unit}/career-site`);
  const data: Schema["GenerateCareerSiteRevision"] = {
    prompt: "Create a career site for our product team.",
    language: "en-US",
  };
  const generated = await app.page.request.post(`${site}/revisions/generate`, { headers, data });
  expect(generated.status(), "generate the site").toBe(201);
  let revision: Schema["CareerSiteRevision"] = await generated.json();
  if (edit) {
    const changes: Schema["SaveCareerSiteRevision"] = {
      document: edit(revision.document),
      language: revision.language,
      parent_revision_id: revision.id,
    };
    const saved = await app.page.request.post(`${site}/revisions`, { headers, data: changes });
    expect(saved.status(), "save the edited site").toBe(201);
    revision = await saved.json();
  }
  const slug = `product-${randomUUID().slice(0, 8)}`;
  expect((await app.page.request.patch(site, { headers, data: { career_site_slug: slug } })).status()).toBe(200);
  const published = await app.page.request.post(`${site}/revisions/${revision.id}/publish`, {
    headers,
    data: { expected_published_revision_id: null },
  });
  expect(published.status(), "publish the site").toBe(200);
  return `/careers/${app.account.organizationSlug}/${slug}`;
}

export type Visitor = { page: Page; errors: string[]; close: () => Promise<void> };

/** An anonymous applicant on a phone, in the project's locale and theme, with video. */
export async function visitorOnPhone(browser: Browser, app: AppDriver, testInfo: TestInfo): Promise<Visitor> {
  const context = await browser.newContext({
    baseURL: app.monitor.appOrigin,
    colorScheme: app.theme,
    viewport: { width: 390, height: 844 },
    hasTouch: true,
    locale: "en-US",
    timezoneId: "UTC",
    recordVideo: { dir: testInfo.outputPath("visitor-video"), size: { width: 390, height: 844 } },
  });
  await context.addInitScript(
    ({ locale, theme }) => {
      localStorage.setItem("veytor.locale", locale);
      localStorage.setItem("veytor.theme", theme);
    },
    { locale: app.locale, theme: app.theme },
  );
  const page = await context.newPage();
  await sendFromOwnAddress(page);
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  page.on("console", (message) => {
    if (message.type() === "error") errors.push(`${message.text()} ${message.location().url}`);
  });
  return { page, errors, close: () => context.close() };
}

/** A photo of a printed resume: a real JPEG, taken from a page that holds only synthetic text. */
export async function photoResume(page: Page, name: string): Promise<Buffer> {
  const sheet = await page.context().newPage();
  await sheet.setContent(`<h1>${name}</h1><p>Software engineer. Synthetic test resume.</p>`);
  const photo = await sheet.screenshot({ type: "jpeg" });
  await sheet.close();
  return photo;
}

/** The job page holds one `JobPosting` script that matches the job. */
export async function expectJobPosting(page: Page, job: OpenJob): Promise<void> {
  const scripts = page.locator('script[type="application/ld+json"]');
  await expect(scripts).toHaveCount(1);
  expect(JSON.parse((await scripts.textContent()) ?? "")).toMatchObject({
    "@type": "JobPosting",
    title: job.title,
    jobLocation: { address: { addressLocality: CITY, addressRegion: "US-CO" } },
    baseSalary: {
      currency: "USD",
      value: { minValue: `${SALARY.min}.00`, maxValue: `${SALARY.max}.00`, unitText: "YEAR" },
    },
  });
}

export type Applicant = { name: string; contact: { email: string } | { phone: string } };

/**
 * Fills and sends the form from the job page. Answers the knockout question
 * with "no". Sends a photo of a resume and ticks no consent unless told otherwise. Fails when opening the form to the confirmation page takes 60 seconds or more.
 */
export async function fastApply(
  page: Page,
  app: AppDriver,
  applicant: Applicant,
  {
    resume: document,
    aiScoring = false,
  }: { resume?: { name: string; mimeType: string; buffer: Buffer }; aiScoring?: boolean } = {},
): Promise<void> {
  const file = document ?? {
    name: "resume.jpg",
    mimeType: "image/jpeg",
    buffer: await photoResume(page, applicant.name),
  };
  const started = Date.now();
  await page.getByTestId("careers-apply").click();
  await expect(page.getByTestId("apply-form")).toBeVisible();
  await page.getByTestId("apply-full_name").fill(applicant.name);
  if ("phone" in applicant.contact) {
    await page.getByTestId("apply-contact-toggle").click();
    await page.getByTestId("apply-phone").fill(applicant.contact.phone);
  } else {
    await page.getByTestId("apply-email").fill(applicant.contact.email);
  }
  await page.getByTestId("apply-resume").setInputFiles(file);
  await page.getByTestId(/^apply-question-.+-no$/).check();
  await expect(page.getByTestId("apply-consent-ai_scoring")).not.toBeChecked();
  await expect(page.getByTestId("apply-consent-talent_pool")).not.toBeChecked();
  if (aiScoring) await page.getByTestId("apply-consent-ai_scoring").check();
  await page.getByTestId("apply-submit").click();
  await expect(page.getByTestId("apply-reference")).toBeVisible();
  const elapsed = Date.now() - started;
  expect(elapsed, "milliseconds from opening the form to the confirmation page").toBeLessThan(60_000);
  await expect(page.getByTestId("apply-receipt")).toContainText(
    app.t(`jobs.fastApply.receipt.${"phone" in applicant.contact ? "phone" : "email"}`),
  );
}

/** The recruiter's board of a job holds no application. */
export async function expectEmptyBoard(app: AppDriver, job: OpenJob): Promise<void> {
  await app.open(`/jobs/${job.id}/pipeline`);
  await expect(app.page.getByTestId("pipeline-columns")).toBeVisible();
  await expect(app.page.getByTestId(/^pipeline-empty-/).first()).toBeVisible();
  await expect(app.page.getByTestId(/^application-open-/)).toHaveCount(0);
}

/**
 * Opens the newest of `count` confirmation emails, checks that opening it confirms nothing, and
 * confirms every listed submission.
 */
export async function confirmByEmail(page: Page, app: AppDriver, email: string, count: number): Promise<void> {
  const link = await emailedConfirmationLink(email, app.account.organizationSlug, count);
  await page.goto(link.toString());
  const confirm = page.getByTestId(/^submission-confirm-/);
  await expect(confirm).toHaveCount(count);
  await expect(page.getByTestId("to-confirm-result")).toHaveCount(0);
  for (let confirmed = 1; confirmed <= count; confirmed++) {
    await confirm.first().click();
    await expect(page.getByTestId("to-confirm-result")).toHaveCount(confirmed);
  }
  await expect(confirm).toHaveCount(0);
}

/** One candidate with an application, a resume, and the knockout flag for every job. */
export async function expectOneCandidate(
  app: AppDriver,
  unit: string,
  applicant: Applicant,
  jobs: OpenJob[],
): Promise<void> {
  const { page } = app;
  const listed = await page.request.get(api(app, `v1/business-units/${unit}/candidates`));
  expect(listed.status()).toBe(200);
  const { items }: Schema["CandidateList"] = await listed.json();
  expect(items.map((item) => item.full_name)).toEqual([applicant.name]);
  for (const job of jobs) {
    await app.open(`/jobs/${job.id}/pipeline`);
    await expect(page.getByTestId(/^application-open-/)).toHaveCount(1);
    await page.getByTestId(/^application-open-/).click();
    await expect(page.getByTestId("application-intake")).toBeVisible();
    await expect(page.getByTestId("intake-knockout-flag")).toBeVisible();
    await expect(page.getByTestId("intake-source")).toBeVisible();
    await expect(page.getByTestId(/^document-download-/)).toBeVisible();
  }
  await app.open(`/candidates/${items[0]?.id}`);
  await expect(page.getByTestId(/^candidate-application-/)).toHaveCount(jobs.length);
  await expect(page.getByTestId(/^candidate-document-/)).toHaveCount(jobs.length);
  if ("phone" in applicant.contact) {
    await expect(page.getByRole("main")).toContainText(applicant.contact.phone);
    await expect(page.getByRole("main")).not.toContainText("@");
  }
}
