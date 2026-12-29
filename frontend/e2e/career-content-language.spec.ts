// The public job and form pages open in the language of the job or site until the visitor chooses one.
// Over mocked public responses. The content is in the project's locale; a choice is the other one.

import { expect, type Page, test } from "@playwright/test";

import type { components } from "../src/lib/api-types.gen";
import type { AppOptions } from "./support/app-test";
import { expectLocalizedStrings, PageMonitor } from "./support/audits";
import { fastApplyForm } from "./support/fast-apply";
import { chooseLocale } from "./support/locale";
import { type AppLocale, translate } from "./support/locale-bundles";

const scenario = test.extend<AppOptions>({
  appLocale: ["en-US", { option: true }],
  appTheme: ["light", { option: true }],
});
scenario.use({ viewport: { width: 390, height: 844 } });

type Schema = components["schemas"];

const organization = "/careers/northstar";
const jobId = "30000000-0000-4000-8000-000000000002";
const englishJobId = "30000000-0000-4000-8000-000000000009";
const jobPage = `${organization}/jobs/${jobId}`;
const poolPage = `${organization}/engineering/talent-pool`;
const api = "/v1/public/organizations/northstar";

const other = (locale: AppLocale): AppLocale => (locale === "en-US" ? "pt-BR" : "en-US");

function job(id: string, language: AppLocale): Schema["PublicJobBody"] {
  return {
    id,
    title: `Fixture role ${language}`,
    language,
    description: "Fixture description.",
    requirements: [],
    career_site_slug: null,
    business_unit: { display_name: "Northstar" },
    department: null,
    location: { country_code: "US", city: "Austin" },
    workplace_type: "onsite",
    opened_at: "2026-01-01T09:00:00Z",
    contract_type: null,
    salary: null,
    posting_json_ld: null,
    postal_code: null,
    valid_through: null,
  };
}

/** The notices in `locale`, so a test can tell which were asked for. */
function privacy(locale: string): Schema["ApplicationForm"]["privacy"] {
  const { controller, privacy_notice, purposes } = fastApplyForm.privacy;
  return {
    controller,
    privacy_notice: { ...privacy_notice, text: `Fixture privacy notice ${locale}.` },
    purposes: purposes.map((item) => ({ ...item, notice: { ...item.notice, text: `Fixture consent ${locale}.` } })),
  };
}

type Asked = { forms: string[]; sent: string[] };

/** Serves a job and a career site in `language`, their forms in any language, and takes submissions. */
async function serve(page: Page, language: AppLocale): Promise<Asked> {
  const asked: Asked = { forms: [], sent: [] };
  const jobs = [job(jobId, language), job(englishJobId, "en-US")];
  await page.route("**/v1/countries", (route) => route.fulfill({ json: { countries: [] } }));
  await page.route("**/v1/portal/capabilities**", (route) =>
    route.fulfill({ json: { phone_form: false, phone_sign_in: false } satisfies Schema["PortalCapabilities"] }),
  );
  await page.route(
    ({ pathname }) => pathname.startsWith(`${api}/`),
    async (route) => {
      const request = route.request();
      const url = new URL(request.url());
      const path = url.pathname.slice(api.length);
      if (request.method() === "POST") {
        asked.sent.push(request.postData() ?? "");
        const receipt: Schema["ApplicationReceipt"] = {
          reference: "0123-ABCD",
          confirmation_token: null,
          challenge_token: null,
        };
        return route.fulfill({ status: 202, json: receipt });
      }
      const locale = url.searchParams.get("locale") ?? "";
      if (path.endsWith("/application-form")) {
        asked.forms.push(locale);
        return route.fulfill({
          json: { ...fastApplyForm, knockout_questions: [], privacy: privacy(locale) },
        });
      }
      if (path.endsWith("/talent-pool-form")) {
        asked.forms.push(locale);
        const { files, form_revision } = fastApplyForm;
        return route.fulfill({ json: { files, form_revision, privacy: privacy(locale) } });
      }
      // The talent pool page reads nothing of the site but its language.
      if (path === "/career-sites/engineering") return route.fulfill({ json: { language } });
      if (path === "/career-sites") return route.fulfill({ json: { items: [] } });
      if (path === "/jobs") {
        return route.fulfill({
          json: { organization: { name: "Northstar" }, items: jobs, next_cursor: null, facets: null },
        });
      }
      const found = jobs.find(({ id }) => path === `/jobs/${id}`);
      return found
        ? route.fulfill({ json: found })
        : route.fulfill({ status: 404, contentType: "application/problem+json", json: { status: 404 } });
    },
  );
  return asked;
}

const stored = (page: Page) => page.evaluate(() => localStorage.getItem("veytor.locale"));

async function inLanguage(page: Page, locale: AppLocale) {
  await expect(page.locator("html")).toHaveAttribute("lang", locale);
  await expect(page.getByTestId("locale-switcher")).toHaveAttribute("data-locale", locale);
}

async function fill(page: Page) {
  await page.getByTestId("apply-full_name").fill("Example Candidate");
  await page.getByTestId("apply-email").fill("candidate@example.test");
  await page.getByTestId("apply-resume").setInputFiles({
    name: "resume.jpg",
    mimeType: "image/jpeg",
    buffer: Buffer.from([0xff, 0xd8, 0xff, 0xe0]),
  });
}

scenario(
  "opens the job and its form in the job's language and stores nothing",
  async ({ page, appLocale: language, baseURL }, testInfo) => {
    const monitor = new PageMonitor(page, new URL(baseURL ?? "").origin);
    const asked = await serve(page, language);

    // The API renders the job's address itself and knows no such job; the app's reads are mocked.
    monitor.expectErrorResponse({ url: new RegExp(`${jobPage}$`), status: 404 });

    await page.goto(jobPage);
    await inLanguage(page, language);
    await expect(page.getByTestId("careers-apply")).toHaveText(translate(language, "jobs.fastApply.apply"));
    await expect(page).toHaveTitle(`Fixture role ${language} - Northstar`);
    await page.screenshot({ path: testInfo.outputPath("content-language-job.png"), fullPage: true });

    await page.getByTestId("careers-apply").click();
    await inLanguage(page, language);
    await expect(page.getByTestId("apply-submit")).toHaveText(translate(language, "jobs.fastApply.submit"));
    await expect(page.getByTestId("apply-consent-ai_scoring-notice")).toContainText(`Fixture consent ${language}.`);
    await expectLocalizedStrings(page, language, {
      literals: /Northstar|Fixture|privacy@example\.test|^\((optional|opcional)\)$/,
    });
    await page.screenshot({ path: testInfo.outputPath("content-language-form.png"), fullPage: true });

    await fill(page);
    await page.getByTestId("apply-submit").click();
    await expect(page.getByTestId("apply-receipt-text")).toHaveText(
      translate(language, "jobs.fastApply.receipt.email"),
    );
    expect(asked.forms).toEqual([language]);
    expect(asked.sent).toHaveLength(1);
    expect(asked.sent[0]).toContain(`"locale":"${language}"`);
    expect(await stored(page)).toBeNull();
    expect(monitor.consoleErrors).toEqual([]);
  },
);

scenario("opens the talent pool form in the site's language", async ({ page, appLocale: language }, testInfo) => {
  const asked = await serve(page, language);

  await page.goto(poolPage);
  await inLanguage(page, language);
  await expect(page.getByTestId("pool-submit")).toHaveText(translate(language, "jobs.poolForm.submit"));
  await expect(page.getByTestId("apply-consent-talent_pool-notice")).toContainText(`Fixture consent ${language}.`);
  await page.screenshot({ path: testInfo.outputPath("content-language-pool.png"), fullPage: true });

  await fill(page);
  await page.getByTestId("apply-consent-talent_pool").check();
  await page.getByTestId("pool-submit").click();
  await expect(page.getByTestId("apply-receipt-text")).toHaveText(translate(language, "jobs.poolForm.receipt.email"));
  expect(asked.forms).toEqual([language]);
  expect(asked.sent[0]).toContain(`"locale":"${language}"`);
  expect(await stored(page)).toBeNull();
});

scenario("keeps a choice from the menu over the job's language", async ({ page, appLocale: language }) => {
  const asked = await serve(page, language);
  const choice = other(language);

  await page.goto(jobPage);
  await inLanguage(page, language);
  await chooseLocale(page, choice);
  await inLanguage(page, choice);
  await expect(page.getByTestId("careers-apply")).toHaveText(translate(choice, "jobs.fastApply.apply"));
  expect(await stored(page)).toBe(choice);

  // The choice made on the earlier page holds on the form.
  await page.getByTestId("careers-apply").click();
  await inLanguage(page, choice);
  await expect(page.getByTestId("apply-consent-ai_scoring-notice")).toContainText(`Fixture consent ${choice}.`);
  expect(asked.forms).toEqual([choice]);
});

scenario("changes the form's language and keeps what was typed", async ({ page, appLocale: language }) => {
  const asked = await serve(page, language);
  const choice = other(language);

  await page.goto(poolPage);
  await inLanguage(page, language);
  await page.getByTestId("apply-full_name").fill("Example Candidate");
  await chooseLocale(page, choice);
  await inLanguage(page, choice);
  await expect(page.getByTestId("apply-consent-talent_pool-notice")).toContainText(`Fixture consent ${choice}.`);
  await expect(page.getByTestId("apply-full_name")).toHaveValue("Example Candidate");
  await page.getByTestId("apply-email").fill("candidate@example.test");
  await page.getByTestId("apply-resume").setInputFiles({
    name: "resume.jpg",
    mimeType: "image/jpeg",
    buffer: Buffer.from([0xff, 0xd8, 0xff, 0xe0]),
  });
  await page.getByTestId("apply-consent-talent_pool").check();
  await page.getByTestId("pool-submit").click();
  await expect(page.getByTestId("apply-receipt-text")).toHaveText(translate(choice, "jobs.poolForm.receipt.email"));
  expect(asked.forms).toEqual([language, choice]);
  expect(asked.sent[0]).toContain(`"locale":"${choice}"`);
});

for (const key of ["veytor.locale", "talvoro.locale"]) {
  scenario(`opens in the language stored as ${key}`, async ({ page, appLocale: language }) => {
    const asked = await serve(page, language);
    const choice = other(language);
    await page.addInitScript(([name, value]) => localStorage.setItem(name, value), [key, choice] as const);

    await page.goto(`${jobPage}/apply`);
    await inLanguage(page, choice);
    await expect(page.getByTestId("apply-submit")).toHaveText(translate(choice, "jobs.fastApply.submit"));
    expect(asked.forms).toEqual([choice]);
  });
}

scenario("keeps a choice for the page load when storage is blocked", async ({ page, appLocale: language }) => {
  await serve(page, language);
  const choice = other(language);
  await page.addInitScript(() => {
    Object.defineProperty(window, "localStorage", {
      get() {
        throw new DOMException("blocked", "SecurityError");
      },
    });
  });

  await page.goto(jobPage);
  await inLanguage(page, language);
  await chooseLocale(page, choice);
  await inLanguage(page, choice);
  await page.getByTestId("careers-apply").click();
  await inLanguage(page, choice);
  await expect(page.getByTestId("apply-submit")).toHaveText(translate(choice, "jobs.fastApply.submit"));
});

scenario("leaves other pages in en-US and follows each job's own language", async ({ page, appLocale: language }) => {
  await serve(page, language);

  await page.goto(jobPage);
  await inLanguage(page, language);
  await page.getByTestId("careers-back").click();
  await expect(page.getByTestId("careers-list")).toBeVisible();
  await inLanguage(page, "en-US");

  await page.getByTestId(`careers-job-link-${englishJobId}`).click();
  await expect(page.getByTestId("careers-apply")).toHaveText(translate("en-US", "jobs.fastApply.apply"));
  await inLanguage(page, "en-US");

  await page.goto("/auth/sign-in");
  await expect(page.locator("html")).toHaveAttribute("lang", "en-US");
  expect(await stored(page)).toBeNull();
});
